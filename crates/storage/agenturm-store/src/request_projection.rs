//! Pure projection of pending waits from admitted observations.

use std::collections::HashMap;

use agenturm_kernel::native_review::NativeRequestKind;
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
    let mut typed = HashMap::new();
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
                let reason = match request.request_kind {
                    NativeRequestKind::Approval => "native_approval_request",
                    NativeRequestKind::UserInput => "native_user_input_request",
                };
                typed.entry(scope).or_insert_with(HashMap::new).insert(
                    request.request_id.as_str(),
                    project(request.request_kind, reason, Some(request.request_id.clone())),
                );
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
                if turn.is_some() && matches!(state.as_str(), "completed" | "interrupted" | "failed") {
                    typed.remove(&scope);
                }
                // Historical lifecycle pauses are owner-level evidence, not identified requests.
                legacy.remove(&scope);
                if state == "paused"
                    && let Some((kind, reason)) = legacy_reason(reason_code.as_deref())
                {
                    if !has_typed_companion(row, kind, &latest) {
                        legacy.insert(scope, project(kind, reason, None));
                    }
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
    let Some((base, "lifecycle")) = row.event_id.rsplit_once(':') else {
        return false;
    };
    if event_position(&row.event_id).0 == row.event_id.as_str() {
        return false;
    }
    let id = format!("{base}:native-request");
    latest
        .get(&(row.harness_id.as_str(), id.as_str()))
        .is_some_and(|sibling| {
            sibling.observed_at_unix_ns == row.observed_at_unix_ns
                && sibling.identity.scope == row.identity.scope
                && sibling.identity.session_id == row.identity.session_id
                && sibling.identity.turn_id == row.identity.turn_id
                && sibling.identity.worker_id == row.identity.worker_id
                && sibling.identity.turn_id.is_some()
                && matches!(&sibling.kind, ObservationKind::NativeRequest(request) if request.request_kind == kind)
        })
}

fn legacy_reason(reason: Option<&str>) -> Option<(NativeRequestKind, &'static str)> {
    match reason? {
        "codex_approval_request" => Some((NativeRequestKind::Approval, "codex_approval_request")),
        "codex_user_input_request" => Some((NativeRequestKind::UserInput, "codex_user_input_request")),
        "kiro_interaction_pending" => Some((NativeRequestKind::UserInput, "kiro_interaction_pending")),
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
