//! Saved task labels and separate retained activity captions.

use agenturm_kernel::{
    ExtensionId, Observation, ObservationKind, ObservationQuery, ObservationScope, ReadSnapshot,
};
use agenturm_store::{SessionPage, SessionSummary, bounded_text_preview};
use agenturm_ui::{HomeEvidence, HomeReview, RecordedTurn};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::native_session_context::SessionKey;
use super::session_evidence::observed_outcome;
use super::{HistoryReader, session_evidence::turn_review};
use agenturm_ui::outcome::ObservedOutcome;
use unicode_segmentation::UnicodeSegmentation;

const MAX_TITLE_BYTES: usize = 256;
const ROSTER_EVIDENCE_LIMIT: usize = 256;
// Keep cold enrichment bounded even when one session dominates the global tail.
pub(super) const UNNAMED_OWNER_LIMIT: usize = 32;
const OWNER_TAIL: usize = 24;

pub(super) fn load(
    store: &impl HistoryReader,
    workspace: &Path,
    page: &SessionPage,
) -> BTreeMap<SessionKey, String> {
    if page.sessions.is_empty() {
        return BTreeMap::new();
    }
    let keys = page
        .sessions
        .iter()
        .map(SessionKey::for_page_session)
        .collect::<BTreeSet<_>>();
    load_titles(store, workspace, &keys)
}

fn load_titles(
    store: &impl HistoryReader,
    workspace: &Path,
    keys: &BTreeSet<SessionKey>,
) -> BTreeMap<SessionKey, String> {
    let tasks = store
        .workspace_ledger(workspace)
        .and_then(|ledger| {
            ledger
                .session_task_titles(store.session_title_store())
                .map_err(|error| error.to_string())
        })
        .unwrap_or_default();
    task_titles(keys, tasks)
}

pub(super) fn review_title(
    store: &impl HistoryReader,
    workspace: &Path,
    turn: &RecordedTurn,
) -> Option<String> {
    // The task ledger here is session-scoped. Never substitute a parent
    // session's title for an exact worker's task.
    if turn.worker_id.is_some() {
        return None;
    }
    let key = SessionKey::new(
        ExtensionId::parse(&turn.harness_id).ok()?,
        turn.session_id.clone(),
        None,
    );
    load_titles(store, workspace, &BTreeSet::from([key.clone()])).remove(&key)
}

#[derive(Default)]
pub(super) struct RosterActivity {
    pub captions: BTreeMap<SessionKey, String>,
    turns: BTreeMap<SessionKey, TurnActivity>,
    pub permission: BTreeMap<SessionKey, Box<str>>,
    observed: BTreeMap<SessionKey, ObservedOutcome>,
}

#[derive(Default)]
struct TurnActivity {
    action_at: Option<u64>,
    material_at: Option<u64>,
    summary: Option<Box<str>>,
}

pub(super) fn roster_activity(store: &impl HistoryReader, page: &SessionPage) -> RosterActivity {
    if page.sessions.is_empty() {
        return RosterActivity::default();
    }
    let query = ObservationQuery {
        snapshot_id: Some(page.snapshot_id),
        ..ObservationQuery::latest(ROSTER_EVIDENCE_LIMIT)
    };
    let Ok((evidence, current_revisions)) = store
        .query_review_history(&query, None, None)
        .and_then(|page| {
            if let Some(page) = page {
                Ok((page, true))
            } else {
                store.query_observations(&query).map(|page| (page, false))
            }
        })
    else {
        return RosterActivity::default();
    };
    if evidence.snapshot_id != page.snapshot_id {
        return RosterActivity::default();
    }
    let keys = page
        .sessions
        .iter()
        .map(SessionKey::for_page_session)
        .collect();
    RosterActivity {
        captions: activity_captions(&keys, &evidence.observations),
        permission: recent_decisions(&page.sessions, &evidence.observations),
        turns: turn_activity(
            &page.sessions,
            &evidence.observations,
            turn_review::Coverage::for_page(current_revisions, evidence.has_more),
        ),
        observed: roster_observed_outcomes(
            &page.sessions,
            &evidence.observations,
            page.snapshot_id,
        ),
    }
}

fn roster_observed_outcomes(
    sessions: &[SessionSummary],
    observations: &[Observation],
    snapshot_id: ReadSnapshot,
) -> BTreeMap<SessionKey, ObservedOutcome> {
    let mut by_owner: BTreeMap<(String, String, Option<String>), Vec<Observation>> =
        BTreeMap::new();
    for row in observations {
        if row.identity.scope != ObservationScope::Session {
            continue;
        }
        let Some(session) = row.identity.session_id.as_deref() else {
            continue;
        };
        by_owner
            .entry((
                row.harness_id.as_str().to_owned(),
                session.to_owned(),
                row.identity.worker_id.clone(),
            ))
            .or_default()
            .push(row.clone());
    }
    let mut outcomes = BTreeMap::new();
    for session in sessions {
        let key = SessionKey::for_page_session(session);
        let turn = session_turn_anchor(session, key.worker_id.as_deref());
        let rows = by_owner
            .get(&(
                key.source.as_str().to_owned(),
                key.session_id.clone(),
                key.worker_id.clone(),
            ))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let scope =
            observed_outcome::OutcomeScope::new(key.source.as_str(), key.session_id.as_str())
                .worker(key.worker_id.as_deref())
                .turn(turn.as_deref());
        let observed = observed_outcome::project(rows, &scope, Some(snapshot_id), false).observed();
        if !observed.is_empty() {
            outcomes.insert(key, observed);
        }
    }
    outcomes
}

fn session_turn_anchor(session: &SessionSummary, worker: Option<&str>) -> Option<String> {
    session
        .lifecycle
        .iter()
        .chain(session.worker_lifecycles.iter())
        .filter(|life| life.worker_id.as_deref() == worker)
        .max_by_key(|life| (life.observed_at_unix_ns, life.turn_id.as_deref()))
        .and_then(|life| life.turn_id.clone())
}

fn recent_decisions(
    sessions: &[SessionSummary],
    observations: &[Observation],
) -> BTreeMap<SessionKey, Box<str>> {
    use agenturm_kernel::permission::PermissionDecisionKind;
    let workers: BTreeMap<_, _> = sessions
        .iter()
        .map(|s| {
            (
                (&s.harness_id, s.session_id.as_str()),
                super::native_session_context::page_worker_id(s),
            )
        })
        .collect();
    let mut latest = BTreeMap::new();
    // A correction can replace a decision with a different kind of event.
    for row in observations {
        let slot = latest
            .entry((&row.harness_id, row.event_id.as_str()))
            .or_insert(row);
        if row.revision > slot.revision {
            *slot = row;
        }
    }
    let mut decisions = BTreeMap::new();
    for row in latest.into_values() {
        let ObservationKind::PermissionDecision(decision) = &row.kind else {
            continue;
        };
        let Some(session) = row.identity.session_id.as_deref() else {
            continue;
        };
        if row.identity.scope != ObservationScope::Session
            || workers
                .get(&(&row.harness_id, session))
                .is_none_or(|worker| worker != &row.identity.worker_id)
        {
            continue;
        }
        let label = match decision.decision {
            PermissionDecisionKind::Allowed => "Allowed",
            PermissionDecisionKind::Denied => "Denied",
        };
        let scope = super::session_evidence::scope_label(decision.scope);
        let summary = if row.identity.worker_id.is_none() {
            format!(
                "{label} · {} · {} · {scope}",
                decision.capability, decision.target
            )
        } else {
            format!("{label} · {scope}")
        };
        let entry = decisions
            .entry(SessionKey::new(
                row.harness_id.clone(),
                session.to_owned(),
                row.identity.worker_id.clone(),
            ))
            .or_insert((0, Box::from("")));
        if row.observed_at_unix_ns >= entry.0 {
            *entry = (row.observed_at_unix_ns, Box::from(summary));
        }
    }
    decisions
        .into_iter()
        .map(|(key, (_, label))| (key, label))
        .collect()
}

fn turn_activity(
    sessions: &[SessionSummary],
    observations: &[Observation],
    coverage: turn_review::Coverage,
) -> BTreeMap<SessionKey, TurnActivity> {
    let mut anchors = BTreeMap::new();
    for row in sessions {
        for life in row.lifecycle.iter().chain(row.worker_lifecycles.iter()) {
            let Some(turn) = life.turn_id.as_deref() else {
                continue;
            };
            anchors.insert(
                (
                    &row.harness_id,
                    row.session_id.as_str(),
                    life.worker_id.as_deref(),
                ),
                (
                    turn,
                    matches!(life.state.as_str(), "completed")
                        || agenturm_kernel::is_failure_outcome(&life.state),
                ),
            );
        }
    }
    let mut turns = BTreeMap::<_, TurnActivity>::new();
    let mut review_events = BTreeMap::<SessionKey, Vec<&Observation>>::new();
    for observation in observations {
        let identity = &observation.identity;
        let (Some(session), Some(turn)) = (&identity.session_id, identity.turn_id.as_deref())
        else {
            continue;
        };
        let Some(&(anchored_turn, is_review)) = anchors.get(&(
            &observation.harness_id,
            session.as_str(),
            identity.worker_id.as_deref(),
        )) else {
            continue;
        };
        if identity.scope != ObservationScope::Session || anchored_turn != turn {
            continue;
        }
        if is_review {
            review_events
                .entry(SessionKey::new(
                    observation.harness_id.clone(),
                    session.clone(),
                    observation.identity.worker_id.clone(),
                ))
                .or_default()
                .push(observation);
        }
        let material = matches!(
            &observation.kind,
            ObservationKind::Check { .. }
                | ObservationKind::FileChange(_)
                | ObservationKind::FileEdit(_)
        );
        // A source-backed start/resume is an action even when no tool has
        // run yet. A consent decision or a telemetry update alone is not.
        let started_or_resumed = matches!(&observation.kind, ObservationKind::Lifecycle { state, .. }
            if matches!(state.as_str(), "running" | "started" | "restored"));
        if material
            || started_or_resumed
            || matches!(
                &observation.kind,
                ObservationKind::Tool { .. }
                    | ObservationKind::McpCall { .. }
                    | ObservationKind::PullRequestRaised { .. }
            )
        {
            let facts = turns
                .entry(SessionKey::new(
                    observation.harness_id.clone(),
                    session.clone(),
                    observation.identity.worker_id.clone(),
                ))
                .or_default();
            let at = Some(observation.observed_at_unix_ns);
            facts.action_at = facts.action_at.max(at);
            if material {
                facts.material_at = facts.material_at.max(at);
            }
        }
    }
    for (key, evidence) in review_events {
        turns.entry(key).or_default().summary = Some(
            turn_review::project(&evidence, coverage)
                .summary
                .into_boxed_str(),
        );
    }
    turns
}

impl RosterActivity {
    pub fn home_evidence(
        &self,
        key: &SessionKey,
        session: &SessionSummary,
        snapshot_id: ReadSnapshot,
        local_day: &std::ops::Range<u64>,
        unreviewed: bool,
    ) -> HomeEvidence {
        let mut evidence = HomeEvidence {
            observed: self.observed.get(key).cloned().map(Box::new),
            ..HomeEvidence::default()
        };
        if unreviewed
            && let Some(life) = session
                .worker_lifecycles
                .iter()
                .filter(|life| agenturm_kernel::is_failure_outcome(&life.state))
                .filter(|life| life.worker_id.is_some() && life.turn_id.is_some())
                .max_by_key(|life| life.observed_at_unix_ns)
            && local_day.contains(&life.observed_at_unix_ns)
        {
            evidence.review = Some(Box::new(HomeReview {
                turn: RecordedTurn {
                    harness_id: session.harness_id.as_str().to_owned(),
                    session_id: session.session_id.clone(),
                    turn_id: life.turn_id.clone().unwrap_or_default(),
                    worker_id: life.worker_id.clone(),
                    snapshot_id,
                    observed_at_unix_ns: life.observed_at_unix_ns,
                    lifecycle: Some((life.state.clone(), life.reason_code.clone())),
                },
                changed_at_unix_ns: life.observed_at_unix_ns,
                summary: Some(if life.state == "failed" {
                    "Worker run failed".into()
                } else {
                    "Worker run interrupted".into()
                }),
            }));
            return evidence;
        }
        let Some(life) = &session.lifecycle else {
            return evidence;
        };
        let Some(turn_id) = &life.turn_id else {
            return evidence;
        };
        let facts = self.turns.get(key);
        match life.state.as_str() {
            "completed" | "failed" | "interrupted" if unreviewed => {
                // The session's latest timestamp can be unrelated (e.g. usage).
                // Only the exact lifecycle and same-turn material facts age review.
                let changed_at_unix_ns = facts
                    .and_then(|facts| facts.material_at)
                    .unwrap_or(0)
                    .max(life.observed_at_unix_ns);
                if local_day.contains(&changed_at_unix_ns) {
                    evidence.review = Some(Box::new(HomeReview {
                        turn: RecordedTurn {
                            harness_id: session.harness_id.as_str().to_owned(),
                            session_id: session.session_id.clone(),
                            turn_id: turn_id.clone(),
                            worker_id: life.worker_id.clone(),
                            snapshot_id,
                            observed_at_unix_ns: changed_at_unix_ns,
                            lifecycle: Some((life.state.clone(), life.reason_code.clone())),
                        },
                        changed_at_unix_ns,
                        summary: facts
                            .and_then(|facts| facts.summary.clone())
                            .or_else(|| Some("Check evidence unavailable on this page".into())),
                    }));
                }
            }
            "running" | "started" | "restored" => {
                evidence.working_at_unix_ns = facts.and_then(|facts| facts.action_at)
            }
            _ => {}
        }
        evidence
    }
}

fn task_titles(
    keys: &BTreeSet<SessionKey>,
    tasks: Vec<(ExtensionId, String, String)>,
) -> BTreeMap<SessionKey, String> {
    let mut by_session = BTreeMap::<(&ExtensionId, &str), Vec<&SessionKey>>::new();
    for key in keys {
        by_session
            .entry((&key.source, key.session_id.as_str()))
            .or_default()
            .push(key);
    }
    let mut titles = BTreeMap::new();
    for (source, session, title) in tasks {
        let Some(title) = safe_title(&title) else {
            continue;
        };
        let Some(page_keys) = by_session.get(&(&source, session.as_str())) else {
            continue;
        };
        for key in page_keys {
            titles
                .entry((*key).clone())
                .and_modify(|prior: &mut Option<String>| {
                    if prior.as_ref() != Some(&title) {
                        *prior = None;
                    }
                })
                .or_insert_with(|| Some(title.clone()));
        }
    }
    titles
        .into_iter()
        .filter_map(|(key, value)| value.map(|title| (key, title)))
        .collect()
}

fn safe_title(text: &str) -> Option<String> {
    if text.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
    }) {
        return None;
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    let probe_end = text
        .grapheme_indices(true)
        .map(|(offset, grapheme)| offset + grapheme.len())
        .take_while(|end| *end <= MAX_TITLE_BYTES)
        .last()
        .unwrap_or(0);
    if probe_end == 0 {
        return None;
    }
    bounded_text_preview(text[..probe_end].to_owned(), probe_end).ok()?;
    if text.len() <= MAX_TITLE_BYTES {
        return Some(text);
    }
    let end = text
        .grapheme_indices(true)
        .map(|(offset, grapheme)| offset + grapheme.len())
        .take_while(|end| *end <= MAX_TITLE_BYTES - '…'.len_utf8())
        .last()?;
    Some(format!("{}…", &text[..end]))
}

fn activity_captions(
    owners: &BTreeSet<SessionKey>,
    observations: &[Observation],
) -> BTreeMap<SessionKey, String> {
    let mut captions = BTreeMap::new();
    for row in observations {
        let Some(session) = row.identity.session_id.as_ref() else {
            continue;
        };
        let key = SessionKey::new(
            row.harness_id.clone(),
            session.clone(),
            row.identity.worker_id.clone(),
        );
        if row.identity.scope == ObservationScope::Session
            && owners.contains(&key)
            && let Some((rank, caption)) = activity_caption(row)
        {
            // Break ties in favor of a specific check/patch over its generic tool
            // event. A later operation always supersedes an earlier check.
            let order = (row.observed_at_unix_ns, rank);
            if captions.get(&key).is_none_or(|(prior, _)| order >= *prior) {
                captions.insert(key, (order, caption));
            }
        }
    }
    captions
        .into_iter()
        .map(|(key, (_, value))| (key, value))
        .collect()
}

pub(super) fn owner_caption(
    store: &agenturm_store::Store,
    snapshot: ReadSnapshot,
    key: &SessionKey,
    worker: Option<&str>,
) -> Option<String> {
    if key.worker_id.as_deref() != worker {
        return None;
    }
    let page = store
        .query_observations(&ObservationQuery {
            snapshot_id: Some(snapshot),
            harness_id: Some(key.source.as_str().into()),
            session_id: Some(key.session_id.clone()),
            ..ObservationQuery::latest(OWNER_TAIL)
        })
        .ok()?;
    if page.snapshot_id != snapshot {
        return None;
    }
    activity_captions(&BTreeSet::from([key.clone()]), &page.observations).remove(key)
}

fn activity_caption(row: &Observation) -> Option<(u8, String)> {
    let outcome = |result: &str| match result {
        "started" => "started",
        "succeeded" => "succeeded",
        "failed" => "failed",
        "denied" => "denied",
        _ => "outcome unknown",
    };
    Some(match &row.kind {
        ObservationKind::PullRequestRaised { repository, number } => (
            3,
            safe_title(&format!("Pull request #{number} · {repository}"))
                .unwrap_or_else(|| format!("Pull request #{number}")),
        ),
        ObservationKind::FileEdit(_) => {
            let (kind, detail) = super::session_evidence::describe_observation(row);
            (3, format!("{kind} · {detail}"))
        }
        ObservationKind::FileChange(change) => (
            3,
            format!(
                "Reported change · {} {}",
                change.files,
                if change.files == 1 { "file" } else { "files" }
            ),
        ),
        ObservationKind::McpCall {
            server,
            tool,
            result,
            ..
        } => {
            let server = server.as_deref().and_then(safe_title);
            let tool = tool.as_deref().and_then(safe_title);
            let target = match (server, tool) {
                (Some(server), Some(tool)) => Some(format!("{server} / {tool}")),
                (Some(server), None) => Some(format!("server {server}")),
                (None, Some(tool)) => Some(format!("tool {tool}")),
                (None, None) => None,
            };
            let mut label = format!("MCP {}", outcome(result));
            if let Some(target) = target {
                label.push_str(" · ");
                label.push_str(&target);
            }
            (3, label)
        }
        ObservationKind::Check { category, result } => {
            let check = match category.as_str() {
                "test" => "Tests",
                "lint" => "Lint",
                "build" => "Build",
                _ => "Check",
            };
            let result = match result.as_str() {
                "passed" => "passed",
                "failed" => "failed",
                _ => "result unknown",
            };
            (3, format!("{check} {result}"))
        }
        ObservationKind::Tool {
            category,
            result,
            operation,
        } => {
            let tool = operation
                .as_deref()
                .map(str::trim)
                .filter(|operation| !operation.is_empty())
                .unwrap_or(match category.as_str() {
                    "file" => "File operation",
                    "shell" => "Shell command",
                    "mcp" => "MCP call",
                    _ => "Tool call",
                });
            (
                2,
                format!(
                    "{} {}",
                    safe_title(tool).unwrap_or_else(|| "Tool".into()),
                    outcome(result)
                ),
            )
        }
        ObservationKind::TraceSpan(_) => (1, "Recorded trace".into()),
        ObservationKind::TraceProgress(_) => (1, "Recorded trace progress".into()),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{FileChange, FileEdit, ObservationIdentity, TraceSpan, TraceStatus};
    use agenturm_store::{ReviewVersion, SessionLifecycle};

    fn summary(state: &str, lifecycle_at: u64) -> SessionSummary {
        SessionSummary {
            harness_id: ExtensionId::parse("fixture.independent").unwrap(),
            session_id: "session".into(),
            observed_at_unix_ns: 200,
            review_version: ReviewVersion {
                read_incarnation: None,
                receipt_sequence: 1,
                retained_observations: 1,
            },
            lifecycle: Some(SessionLifecycle {
                observed_at_unix_ns: lifecycle_at,
                state: state.into(),
                reason_code: None,
                worker_id: Some("worker".into()),
                turn_id: Some("current".into()),
            }),
            worker_lifecycles: Vec::new(),
            worker_lifecycles_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
        }
    }

    fn event(session: &SessionSummary, at: u64, kind: ObservationKind) -> Observation {
        let life = session.lifecycle.as_ref().unwrap();
        Observation {
            harness_id: session.harness_id.clone(),
            identity: ObservationIdentity {
                worker_id: life.worker_id.clone(),
                turn_id: life.turn_id.clone(),
                ..ObservationIdentity::session(session.session_id.clone())
            },
            event_id: format!("event-{at}"),
            revision: 0,
            observed_at_unix_ns: at,
            kind,
        }
    }

    #[test]
    fn recent_permission_uses_explicit_decisions_and_respects_worker_disclosure() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        let mut session = summary("running", 100);
        let mut decision = event(
            &session,
            101,
            ObservationKind::PermissionDecision(PermissionDecision {
                request_id: None,
                decision: PermissionDecisionKind::Allowed,
                capability: "shell".into(),
                target: "cargo test".into(),
                scope: PermissionScope::Once,
                origin: PermissionOrigin::User,
            }),
        );
        let labels = |s: &SessionSummary, rows: &[Observation]| {
            recent_decisions(std::slice::from_ref(s), rows)
                .into_values()
                .next()
        };
        assert_eq!(
            labels(&session, std::slice::from_ref(&decision)).as_deref(),
            Some("Allowed · once")
        );
        session.lifecycle.as_mut().unwrap().worker_id = None;
        assert!(labels(&session, std::slice::from_ref(&decision)).is_none());
        decision.identity.worker_id = None;
        assert_eq!(
            labels(&session, std::slice::from_ref(&decision)).as_deref(),
            Some("Allowed · shell · cargo test · once")
        );
        let mut correction = decision.clone();
        correction.revision += 1;
        correction.kind = ObservationKind::SessionStarted;
        assert!(labels(&session, &[decision, correction]).is_none());
    }

    fn home(session: &SessionSummary, events: &[Observation], unreviewed: bool) -> HomeEvidence {
        let activity = RosterActivity {
            turns: turn_activity(
                std::slice::from_ref(session),
                events,
                turn_review::Coverage::Complete,
            ),
            ..Default::default()
        };
        activity.home_evidence(
            &SessionKey::new(
                session.harness_id.clone(),
                session.session_id.clone(),
                super::super::native_session_context::page_worker_id(session),
            ),
            session,
            ReadSnapshot::from(7),
            &(100..u64::MAX),
            unreviewed,
        )
    }

    fn check() -> ObservationKind {
        ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        }
    }

    fn usage() -> ObservationKind {
        ObservationKind::Usage {
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(100_000),
        }
    }

    #[test]
    fn home_review_uses_lifecycle_or_exact_turn_material_time() {
        let today = summary("failed", 105);
        let review = home(&today, &[event(&today, 200, usage())], true)
            .review
            .unwrap();
        assert_eq!(review.changed_at_unix_ns, 105);
        assert_eq!(review.turn.harness_id, today.harness_id.as_str());
        assert_eq!(review.turn.session_id, today.session_id);
        assert_eq!(review.turn.turn_id, "current");
        assert_eq!(review.turn.worker_id.as_deref(), Some("worker"));
        assert_eq!(review.turn.snapshot_id, ReadSnapshot::from(7));
        assert_eq!(review.turn.lifecycle, Some(("failed".into(), None)));
        assert!(home(&today, &[], false).review.is_none());

        let older = summary("completed", 90);
        let mut wrong_turn = event(&older, 180, check());
        wrong_turn.identity.turn_id = Some("other".into());
        let mut wrong_worker = event(&older, 181, check());
        wrong_worker.identity.worker_id = None;
        let mut wrong_source = event(&older, 182, check());
        wrong_source.harness_id = ExtensionId::parse("fixture.other").unwrap();
        let mut wrong_session = event(&older, 183, check());
        wrong_session.identity.session_id = Some("other".into());
        let mut events = vec![
            wrong_turn,
            wrong_worker,
            wrong_source,
            wrong_session,
            event(&older, 200, usage()),
        ];
        assert!(home(&older, &events, true).review.is_none());
        events.push(event(&older, 110, check()));
        assert_eq!(
            home(&older, &events, true)
                .review
                .unwrap()
                .changed_at_unix_ns,
            110
        );
    }

    #[test]
    fn home_and_exact_review_share_the_pi_check_before_edit_summary() {
        let mut pi = summary("completed", 130);
        pi.harness_id = ExtensionId::parse("fixture.pi").unwrap();
        let change = agenturm_kernel::pi_file_change(
            "edit",
            Some(&serde_json::json!({
                "path": "src/routes.rs", "oldText": "old route", "newText": "new route"
            })),
        )
        .unwrap();
        let observations = vec![
            event(&pi, 110, check()),
            event(&pi, 120, ObservationKind::FileChange(change)),
            event(
                &pi,
                130,
                ObservationKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: None,
                },
            ),
        ];
        let review = home(&pi, &observations, true).review.unwrap();
        let (rows, table, targets) = super::super::session_evidence::turn_review_rows(
            &agenturm_kernel::Snapshot {
                observations,
                ..Default::default()
            },
            &review.turn,
            Some("Route cleanup"),
            turn_review::Coverage::Complete,
        );
        let wording = review.summary.as_deref().unwrap();
        assert!(wording.contains("Reported change after"), "{wording}");
        assert!(wording.contains("passed"), "{wording}");
        assert!(
            rows.iter()
                .any(|row| row.label == "Checks and edits" && row.value == wording)
        );
        assert_eq!(targets.events[targets.selected.unwrap()].0, "event-120");
        assert_eq!(table.context[0].value, "Route cleanup");
        // FileChange has an admitted count, not a public path.
        assert!(!format!("{rows:?}{table:?}").contains("src/routes.rs"));
    }

    #[test]
    fn home_working_requires_an_action_on_the_current_active_turn() {
        let mut active = summary("running", 105);
        let mut prior = event(&active, 190, check());
        prior.identity.turn_id = Some("prior".into());
        let mut events = vec![prior, event(&active, 200, usage())];
        assert!(home(&active, &events, true).working_at_unix_ns.is_none());
        events.push(event(
            &active,
            105,
            ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        ));
        assert_eq!(home(&active, &events, false).working_at_unix_ns, Some(105));
        events.extend([
            event(
                &active,
                130,
                ObservationKind::Tool {
                    category: "read".into(),
                    result: "ok".into(),
                    operation: None,
                },
            ),
            event(&active, 120, check()),
        ]);
        assert_eq!(home(&active, &events, false).working_at_unix_ns, Some(130));
        active.lifecycle.as_mut().unwrap().state = "paused".into();
        assert!(home(&active, &events, true).working_at_unix_ns.is_none());
        active.lifecycle = None;
        assert!(home(&active, &events, true).working_at_unix_ns.is_none());
    }

    #[test]
    fn cold_owner_caption_uses_exact_pinned_work_not_another_workers_or_a_later_receipt() {
        let mut store = agenturm_store::Store::open(":memory:").unwrap();
        let session = summary("running", 10);
        let key = SessionKey::new(
            session.harness_id.clone(),
            session.session_id.clone(),
            Some("worker".into()),
        );
        let tool = || ObservationKind::Tool {
            category: "file".into(),
            result: "started".into(),
            operation: None,
        };
        let mut coarse = event(&session, 10, tool());
        coarse.event_id = "z-coarse".into();
        let mut sibling = event(&session, 11, tool());
        sibling.identity.worker_id = None;
        let batch = |prior, next, rows: &[Observation]| {
            agenturm_store::ObservationBatch::from_observations(
                key.source.as_str(),
                prior,
                next,
                rows,
            )
            .unwrap()
        };
        store
            .commit_batch(&batch(
                None,
                "one",
                &[event(&session, 10, check()), coarse, sibling],
            ))
            .unwrap();
        let pinned = store.observation_page(1).unwrap().snapshot_id;
        // The session falls entirely outside the global roster evidence tail.
        let mut other = session.clone();
        other.session_id = "busy-owner".into();
        let busy = (0..=ROSTER_EVIDENCE_LIMIT)
            .map(|i| event(&other, 20 + i as u64, usage()))
            .collect::<Vec<_>>();
        store
            .commit_batch(&batch(Some("one"), "two", &busy))
            .unwrap();
        let busy_snapshot = store.observation_page(1).unwrap().snapshot_id;
        assert_eq!(
            owner_caption(&store, busy_snapshot, &key, Some("worker")).as_deref(),
            Some("Tests passed")
        );
        assert!(owner_caption(&store, busy_snapshot, &key, Some("absent")).is_none());
        store
            .commit_batch(&batch(
                Some("two"),
                "three",
                &[event(&session, 400, tool())],
            ))
            .unwrap();
        let latest = store.observation_page(1).unwrap().snapshot_id;
        assert_eq!(
            owner_caption(&store, pinned, &key, Some("worker")).as_deref(),
            Some("Tests passed")
        );
        assert_eq!(
            owner_caption(&store, latest, &key, Some("worker")).as_deref(),
            Some("File operation started")
        );
    }

    #[test]
    fn home_evidence_publishes_observed_outcome_and_missing_checks_are_not_failure() {
        let session = summary("completed", 130);
        let key = SessionKey::new(
            session.harness_id.clone(),
            session.session_id.clone(),
            super::super::native_session_context::page_worker_id(&session),
        );
        let mut edit = event(
            &session,
            120,
            ObservationKind::FileEdit(FileEdit {
                added: 3,
                updated: 1,
                ..FileEdit::default()
            }),
        );
        edit.identity.operation_id = Some("edit-op".into());
        let observed = roster_observed_outcomes(
            std::slice::from_ref(&session),
            &[edit],
            ReadSnapshot::from(7),
        );
        let activity = RosterActivity {
            observed,
            ..Default::default()
        };
        let home = activity.home_evidence(
            &key,
            &session,
            ReadSnapshot::from(7),
            &(100..u64::MAX),
            false,
        );
        let observed = home.observed.expect("observed outcome published");
        assert_eq!(observed.changes, vec!["4 files changed (reported)"]);
        assert!(observed.checks.is_empty());
        assert!(observed.git.is_empty());
        assert!(
            observed.failures.is_empty(),
            "no check recorded is not a failure: {observed:?}"
        );
    }

    #[test]
    fn home_evidence_keeps_observed_work_on_worker_failure_review_path() {
        let mut session = summary("failed", 130);
        session
            .worker_lifecycles
            .push(agenturm_store::SessionLifecycle {
                observed_at_unix_ns: 130,
                state: "failed".into(),
                reason_code: None,
                worker_id: Some("worker".into()),
                turn_id: Some("current".into()),
            });
        let key = SessionKey::new(
            session.harness_id.clone(),
            session.session_id.clone(),
            super::super::native_session_context::page_worker_id(&session),
        );
        let mut change = event(
            &session,
            120,
            ObservationKind::FileChange(FileChange {
                files: 2,
                digest: "a".repeat(64),
            }),
        );
        change.identity.operation_id = Some("change-op".into());
        let observed = roster_observed_outcomes(
            std::slice::from_ref(&session),
            &[change],
            ReadSnapshot::from(7),
        );
        let activity = RosterActivity {
            observed,
            ..Default::default()
        };
        let home = activity.home_evidence(
            &key,
            &session,
            ReadSnapshot::from(7),
            &(100..u64::MAX),
            true,
        );
        assert!(home.review.is_some());
        let observed = home
            .observed
            .expect("observed outcome survives review path");
        assert_eq!(observed.changes, vec!["2 files changed (reported)"]);
        assert!(observed.failures.is_empty());
    }

    #[test]
    fn session_titles_revoked_title_never_falls_back_to_activity_or_cache() {
        let source = ExtensionId::parse("harness.synthetic-title").unwrap();
        let key = SessionKey::new(source.clone(), "same-session", None);
        let keys = BTreeSet::from([key.clone()]);
        assert_eq!(
            task_titles(
                &keys,
                vec![(source.clone(), "same-session".into(), "Saved title".into())]
            )
            .get(&key)
            .map(String::as_str),
            Some("Saved title")
        );
        // A cleared or revoked title is not retained in a cache, and it never
        // becomes the recorded activity caption.
        assert!(task_titles(&keys, vec![]).is_empty());
        assert!(
            task_titles(
                &keys,
                vec![(source.clone(), "same-session".into(), "   ".into())]
            )
            .is_empty()
        );
        let owners = keys.clone();
        let observed = activity_captions(
            &owners,
            &[Observation {
                harness_id: source,
                identity: ObservationIdentity::session("same-session"),
                event_id: "check".into(),
                revision: 0,
                observed_at_unix_ns: 5,
                kind: check(),
            }],
        );
        assert_eq!(observed.get(&key).map(String::as_str), Some("Tests passed"));
        assert!(
            task_titles(&keys, vec![]).is_empty(),
            "activity caption is never promoted to a task title"
        );
    }

    #[test]
    fn saved_titles_and_activity_captions_use_exact_source_and_session_keys() {
        let codex = ExtensionId::parse("harness.codex").unwrap();
        let pi = ExtensionId::parse("harness.pi").unwrap();
        let trace = ExtensionId::parse("otlp.collector").unwrap();
        let selected = |source: &ExtensionId| SessionKey::new(source.clone(), "same-session", None);
        let keys = BTreeSet::from([selected(&codex), selected(&pi)]);
        let titles = task_titles(
            &keys,
            vec![
                (
                    codex.clone(),
                    "same-session".into(),
                    "  Verify   retry logic  ".into(),
                ),
                (
                    codex.clone(),
                    "same-session".into(),
                    "Verify retry logic".into(),
                ),
                (
                    pi.clone(),
                    "same-session".into(),
                    "Authorization: Bearer synthetic".into(),
                ),
                (
                    pi.clone(),
                    "other-session".into(),
                    "Unrelated explicit title".into(),
                ),
            ],
        );
        assert_eq!(
            titles,
            BTreeMap::from([(selected(&codex), "Verify retry logic".into())])
        );
        let worker_key = SessionKey::new(codex.clone(), "same-session", Some("child".into()));
        assert_eq!(
            task_titles(
                &BTreeSet::from([worker_key.clone()]),
                vec![(codex.clone(), "same-session".into(), "Changelog".into())]
            ),
            BTreeMap::from([(worker_key, "Changelog".into())])
        );
        assert!(
            task_titles(
                &keys,
                vec![
                    (codex.clone(), "same-session".into(), "First task".into()),
                    (
                        codex.clone(),
                        "same-session".into(),
                        "Competing task".into()
                    ),
                ]
            )
            .is_empty()
        );
        let row = |harness_id: ExtensionId, kind| Observation {
            harness_id,
            identity: ObservationIdentity::session("same-session"),
            event_id: "fixture".into(),
            revision: 0,
            observed_at_unix_ns: 1,
            kind,
        };
        let owners = keys.into_iter().collect();
        let derived = activity_captions(
            &owners,
            &[
                row(
                    codex.clone(),
                    ObservationKind::Message {
                        role: "user".into(),
                    },
                ),
                row(
                    pi.clone(),
                    ObservationKind::FileEdit(agenturm_kernel::FileEdit {
                        added: 0,
                        updated: 1,
                        deleted: 0,
                        moved: 0,
                    }),
                ),
                row(
                    trace,
                    ObservationKind::TraceSpan(TraceSpan {
                        trace_id: "1".repeat(32),
                        span_id: "2".repeat(16),
                        target_source_id: Some(codex.as_str().into()),
                        target_operation_id: None,
                        parent_span_id: None,
                        started_at_unix_ns: 0,
                        status: TraceStatus::Ok,
                    }),
                ),
            ],
        );
        assert_eq!(
            derived,
            BTreeMap::from([(selected(&pi), "File edit · 1 updated".into())])
        );
        assert!(activity_captions(&owners, &[]).is_empty());
        assert!(safe_title("Hidden\x1b title").is_none());
    }
}
