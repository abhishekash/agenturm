//! Pure projection of pending waits from admitted observations.

use std::collections::HashMap;

use agenturm_kernel::native_review::{NativeRequestKind, NativeRequestState};
use agenturm_kernel::{Observation, ObservationKind, ObservationScope};

use crate::WorkspaceAnchor;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedRequest {
    pub owner: WorkspaceAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub kind: NativeRequestKind,
    pub reason: &'static str,
    pub request_id: Option<String>,
}

/// Replay the latest revision of each source event before interpreting its scope or kind.
pub fn pending_requests(rows: &[Observation]) -> Vec<ProjectedRequest> {
    let mut latest = HashMap::new();
    for row in rows {
        let stored = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > stored.revision {
            *stored = row;
        }
    }
    let mut ordered: Vec<_> = latest.values().copied().collect();
    ordered.sort_unstable_by_key(|row| {
        (
            row.harness_id.as_str(),
            row.observed_at_unix_ns,
            event_position(&row.event_id),
        )
    });

    // Group typed waits by exact owner so a terminal turn event clears only that owner.
    let mut typed = HashMap::<_, HashMap<&str, ProjectedRequest>>::new();
    let mut legacy = HashMap::new();
    for row in ordered {
        let Some(session) = row.identity.session_id.as_deref() else {
            continue;
        };
        if row.identity.scope != ObservationScope::Session {
            continue;
        }
        let turn = row.identity.turn_id.as_deref();
        let scope = (
            row.harness_id.as_str(),
            session,
            turn,
            row.identity.worker_id.as_deref(),
        );
        let project = |kind, reason, request_id| ProjectedRequest {
            owner: WorkspaceAnchor {
                harness_id: row.harness_id.clone(),
                session_id: session.into(),
                worker_id: row.identity.worker_id.clone(),
                turn_id: row.identity.turn_id.clone(),
            },
            event_id: row.event_id.clone(),
            revision: row.revision,
            timestamp: row.observed_at_unix_ns,
            kind,
            reason,
            request_id,
        };
        match &row.kind {
            ObservationKind::NativeRequest(request) if turn.is_some() => {
                if request.state == NativeRequestState::Closed {
                    if let Some(waits) = typed.get_mut(&scope) {
                        let id = request.request_id.as_str();
                        if waits.get(id).is_some_and(|wait: &ProjectedRequest| {
                            wait.kind == request.request_kind
                        }) {
                            waits.remove(id);
                        }
                    }
                    continue;
                }
                let reason = match request.request_kind {
                    NativeRequestKind::Approval => "native_approval_request",
                    NativeRequestKind::UserInput => "native_user_input_request",
                };
                let mut projected = project(
                    request.request_kind,
                    reason,
                    Some(request.request_id.clone()),
                );
                if let Some(sibling) = exact_companion(row, "native-request", "lifecycle", &latest)
                    && let ObservationKind::Lifecycle { state, reason_code } = &sibling.kind
                    && state == "paused"
                    && let Some((kind, reason)) = legacy_reason(reason_code.as_deref())
                    && kind == request.request_kind
                {
                    // Preserve the previously exposed reference and its seen
                    // ledger entry; use the native ID for transition matching.
                    projected.event_id.clone_from(&sibling.event_id);
                    projected.reason = reason;
                }
                typed
                    .entry(scope)
                    .or_insert_with(HashMap::new)
                    .insert(request.request_id.as_str(), projected);
            }
            ObservationKind::PermissionDecision(decision) => {
                if let Some(id) = decision.request_id.as_deref()
                    && let Some(waits) = typed.get_mut(&scope)
                {
                    waits.remove(id);
                }
            }
            ObservationKind::Lifecycle { state, reason_code } => {
                // Only explicit terminal lifecycle evidence for this turn closes typed waits.
                if turn.is_some()
                    && matches!(
                        state.as_str(),
                        "completed" | "ended" | "interrupted" | "failed" | "cancelled" | "canceled"
                    )
                {
                    typed.remove(&scope);
                }
                // Historical lifecycle pauses are owner-level evidence, not identified requests.
                legacy.remove(&scope);
                if state == "paused"
                    && let Some((kind, reason)) = legacy_reason(reason_code.as_deref())
                    && !has_typed_companion(row, kind, &latest)
                {
                    legacy.insert(scope, project(kind, reason, None));
                }
            }
            _ => {}
        }
    }

    let mut pending: Vec<_> = typed
        .into_values()
        .flat_map(HashMap::into_values)
        .chain(legacy.into_values())
        .collect();
    pending.sort_unstable_by(|a, b| {
        (b.timestamp, &b.owner.harness_id, &b.event_id).cmp(&(
            a.timestamp,
            &a.owner.harness_id,
            &a.event_id,
        ))
    });
    pending
}

// Codex can emit two facts from one rollout record. Require the exact sibling
// event plus matching scope, clock and kind, not just a pause at the same owner.
fn has_typed_companion(
    row: &Observation,
    kind: NativeRequestKind,
    latest: &HashMap<(&str, &str), &Observation>,
) -> bool {
    exact_companion(row, "lifecycle", "native-request", latest).is_some_and(|sibling| {
        matches!(&sibling.kind, ObservationKind::NativeRequest(request) if request.request_kind == kind && request.state == NativeRequestState::Requested)
    })
}

fn exact_companion<'a>(
    row: &Observation,
    role: &str,
    companion: &str,
    latest: &HashMap<(&str, &str), &'a Observation>,
) -> Option<&'a Observation> {
    let (base, suffix) = row.event_id.rsplit_once(':')?;
    if suffix != role || event_position(&row.event_id).0 == row.event_id.as_str() {
        return None;
    }
    let id = format!("{base}:{companion}");
    latest
        .get(&(row.harness_id.as_str(), id.as_str()))
        .copied()
        .filter(|sibling| {
            sibling.revision == row.revision
                && sibling.observed_at_unix_ns == row.observed_at_unix_ns
                && sibling.identity.scope == row.identity.scope
                && sibling.identity.session_id == row.identity.session_id
                && sibling.identity.turn_id == row.identity.turn_id
                && sibling.identity.worker_id == row.identity.worker_id
                && sibling.identity.turn_id.is_some()
        })
}

fn legacy_reason(reason: Option<&str>) -> Option<(NativeRequestKind, &'static str)> {
    match reason? {
        "codex_approval_request" => Some((NativeRequestKind::Approval, "codex_approval_request")),
        "codex_user_input_request" => {
            Some((NativeRequestKind::UserInput, "codex_user_input_request"))
        }
        "kiro_interaction_pending" => {
            Some((NativeRequestKind::UserInput, "kiro_interaction_pending"))
        }
        _ => None,
    }
}

pub fn event_position(event_id: &str) -> (&str, u64, &str) {
    // Codex rollout offsets are decimal; lexical order breaks at digit boundaries.
    if event_id.starts_with("codex:")
        && let Some((position, _)) = event_id.rsplit_once(':')
        && let Some((rollout, offset)) = position.rsplit_once(':')
        && let Ok(offset) = offset.parse()
    {
        return (rollout, offset, event_id);
    }
    (event_id, 0, event_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::native_review::NativeRequest;
    use agenturm_kernel::permission::{
        PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
    };
    use agenturm_kernel::{ExtensionId, ObservationIdentity};

    fn row(source: &str, id: &str, time: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session("session");
        identity.turn_id = Some("turn".into());
        Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: time,
            kind,
        }
    }

    fn request(id: &str, kind: NativeRequestKind) -> ObservationKind {
        ObservationKind::NativeRequest(NativeRequest {
            request_id: id.repeat(64),
            request_kind: kind,
            state: NativeRequestState::Requested,
        })
    }

    fn answer(id: &str) -> ObservationKind {
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: Some(id.repeat(64)),
            decision: PermissionDecisionKind::Denied,
            capability: "shell".into(),
            target: "command".into(),
            scope: PermissionScope::Session,
            origin: PermissionOrigin::User,
        })
    }

    fn lifecycle(state: &str, reason: Option<&str>) -> ObservationKind {
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason.map(str::to_owned),
        }
    }

    #[test]
    fn answers_close_only_the_exact_request_and_scope() {
        let source = "harness.fixture";
        let a = row(
            source,
            "first",
            1,
            request("a", NativeRequestKind::Approval),
        );
        let b = row(
            source,
            "second",
            2,
            request("b", NativeRequestKind::UserInput),
        );
        let resolved = row(source, "answer", 3, answer("a"));
        let mut other_scope = row(source, "worker answer", 4, answer("b"));
        other_scope.identity.worker_id = Some("worker".into());
        let other_turn = {
            let mut end = row(source, "turn end", 5, lifecycle("completed", None));
            end.identity.turn_id = Some("other".into());
            end
        };
        let running = row(source, "running", 6, lifecycle("running", None));
        let success = row(
            source,
            "tool",
            7,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
                operation: None,
            },
        );
        let mut rows = vec![success, resolved, b, other_turn, other_scope, running, a];
        let pending = pending_requests(&rows);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "second");
        assert_eq!(pending[0].kind, NativeRequestKind::UserInput);
        assert_eq!(pending[0].reason, "native_user_input_request");
        assert_eq!(pending[0].request_id, Some("b".repeat(64)));
        rows.push(row(source, "end", 8, lifecycle("interrupted", None)));
        assert!(pending_requests(&rows).is_empty());
    }

    #[test]
    fn matched_closure_without_a_decision_leaves_the_other_round_open() {
        let source = "fixture.partial";
        let a = row(
            source,
            "ask-a",
            1,
            request("a", NativeRequestKind::Approval),
        );
        let b = row(
            source,
            "ask-b",
            1,
            request("b", NativeRequestKind::Approval),
        );
        let ObservationKind::NativeRequest(mut closure) = request("a", NativeRequestKind::Approval)
        else {
            unreachable!()
        };
        closure.state = NativeRequestState::Closed;
        let closed = row(source, "closed", 2, ObservationKind::NativeRequest(closure));
        let pending = pending_requests(&[closed, a, b]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "ask-b");
    }

    #[test]
    fn revisions_replace_old_kinds_and_scopes_before_replay() {
        let source = "harness.fixture";
        let old = row(
            source,
            "request",
            1,
            request("a", NativeRequestKind::Approval),
        );
        let mut moved = old.clone();
        moved.revision = 1;
        moved.identity.session_id = Some("corrected".into());
        let mut old_answer = row(source, "answer", 2, answer("a"));
        old_answer.identity = moved.identity.clone();
        let mut moved_answer = old_answer.clone();
        moved_answer.revision = 1;
        moved_answer.identity = old.identity.clone();
        let pending =
            pending_requests(&[moved.clone(), old.clone(), moved_answer.clone(), old_answer]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].owner.session_id, "corrected");
        assert_eq!(pending[0].revision, 1);
        assert_eq!(pending[0].reason, "native_approval_request");
        let mut replacement = moved;
        replacement.revision = 2;
        replacement.identity = ObservationIdentity::source();
        replacement.kind = ObservationKind::Activity {
            category: "other".into(),
        };
        assert!(pending_requests(&[old, replacement, moved_answer]).is_empty());
    }

    #[test]
    fn duplicate_delivery_and_identical_ids_do_not_cross_sources() {
        let a = row(
            "harness.fixture",
            "same",
            1,
            request("a", NativeRequestKind::Approval),
        );
        let mut b = a.clone();
        b.harness_id = ExtensionId::parse("harness.fixture.other").unwrap();
        let resolved = row("harness.fixture", "answer", 2, answer("a"));
        assert_eq!(
            pending_requests(&[a.clone(), b.clone(), a.clone()]).len(),
            2
        );
        let pending = pending_requests(&[resolved.clone(), a.clone(), b.clone(), resolved, a]);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].owner.harness_id, b.harness_id);
    }

    #[test]
    fn legacy_waits_use_numeric_offsets_and_only_exact_companions_deduplicate() {
        let source = "harness.codex";
        let pause = row(
            source,
            "codex:rollout:9:lifecycle",
            1,
            lifecycle("paused", Some("codex_approval_request")),
        );
        let resume = row(
            source,
            "codex:rollout:10:lifecycle",
            1,
            lifecycle("running", None),
        );
        assert!(pending_requests(&[resume, pause.clone()]).is_empty());
        let typed = row(
            source,
            "codex:rollout:9:native-request",
            1,
            request("a", NativeRequestKind::Approval),
        );
        let paired = pending_requests(&[pause.clone(), typed.clone()]);
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].event_id, pause.event_id);
        assert_eq!(paired[0].reason, "codex_approval_request");
        assert!(paired[0].request_id.is_some());
        let answered = row(source, "codex:rollout:11:decision", 1, answer("a"));
        assert!(pending_requests(&[pause.clone(), answered, typed.clone()]).is_empty());
        let mut distinct = typed;
        distinct.event_id = "codex:rollout:8:native-request".into();
        let pending = pending_requests(&[pause, distinct]);
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .any(|row| row.reason == "codex_approval_request" && row.request_id.is_none())
        );
    }
}
