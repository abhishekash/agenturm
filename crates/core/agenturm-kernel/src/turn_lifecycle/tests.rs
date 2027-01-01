use std::collections::BTreeSet;

use super::*;
use crate::{ExtensionId, Observation, ObservationIdentity, ObservationKind, ReadSnapshot};

const SOURCE: &str = "harness.synthetic-kernel-e02";
const SESSION: &str = "kernel-session";
const TURN: &str = "kernel-turn";
const WORKER: &str = "kernel-worker";

fn row(event_id: &str, revision: u32, at: u64, state: &str) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision,
        identity,
        observed_at_unix_ns: at,
        kind: ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    }
}

fn with_source(mut row: Observation, source: &str) -> Observation {
    row.harness_id = ExtensionId::parse(source).unwrap();
    row
}

fn with_session(mut row: Observation, session: &str) -> Observation {
    row.identity.session_id = Some(session.into());
    row
}

fn with_worker(mut row: Observation, worker: Option<&str>) -> Observation {
    row.identity.worker_id = worker.map(str::to_owned);
    row
}

fn with_turn(mut row: Observation, turn: &str) -> Observation {
    row.identity.turn_id = Some(turn.into());
    row
}

fn with_reason(mut row: Observation, reason: &str) -> Observation {
    if let ObservationKind::Lifecycle { reason_code, .. } = &mut row.kind {
        *reason_code = Some(reason.into());
    }
    row
}

fn kinds(turn: &TurnLifecycle) -> Vec<TurnTransitionKind> {
    turn.transitions
        .iter()
        .map(|transition| transition.kind)
        .collect()
}

#[test]
fn repeated_running_signals_collapse_into_one_start_and_outcome() {
    let mut tool = row("tool-row", 0, 12, "running");
    tool.kind = ObservationKind::Tool {
        category: "shell".into(),
        result: "started".into(),
        operation: None,
    };
    let rows = [
        row("start", 0, 10, "running"),
        row("progress-1", 0, 11, "running"),
        tool,
        row("progress-2", 0, 13, "running"),
        row("end", 0, 14, "completed"),
    ];
    let refs: Vec<&Observation> = rows.iter().collect();
    let turns = reduce_turn_lifecycles(&refs, Some(ReadSnapshot::from(1)), false);
    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert_eq!(
        turn.key,
        TurnKey {
            source_id: ExtensionId::parse(SOURCE).unwrap(),
            session_id: SESSION.into(),
            worker_id: Some(WORKER.into()),
            turn_id: TURN.into(),
        }
    );
    assert_eq!(
        kinds(turn),
        vec![TurnTransitionKind::Started, TurnTransitionKind::Completed]
    );
    assert_eq!(turn.started().unwrap().fact.event_id, "start");
    assert_eq!(turn.outcome.state, OutcomeState::Completed);
    assert_eq!(turn.outcome.fact.event_id, "end");
    assert_eq!(turn.outcome.fact.snapshot_id, Some(ReadSnapshot::from(1)));
    assert_eq!(turn.signal_count, 4);
    assert_eq!(turn.collapsed_running_updates, 2);
}

#[test]
fn partial_page_proves_progress_without_fabricated_start() {
    let rows = [
        row("progress-1", 0, 10, "running"),
        row("progress-2", 0, 11, "running"),
    ];
    let refs: Vec<&Observation> = rows.iter().collect();
    let complete = reduce_turn_lifecycles(&refs, None, false);
    assert_eq!(complete.len(), 1);
    assert_eq!(complete[0].started().unwrap().fact.event_id, "progress-1");
    assert_eq!(complete[0].collapsed_running_updates, 1);

    let partial = reduce_turn_lifecycles(&refs, None, true);
    assert_eq!(partial.len(), 1);
    assert!(partial[0].started().is_none());
    assert!(
        partial[0]
            .transitions
            .iter()
            .all(|transition| transition.kind != TurnTransitionKind::Started)
    );
    assert_eq!(partial[0].outcome.state, OutcomeState::Running);
    assert_eq!(partial[0].outcome.fact.event_id, "progress-2");
    assert_eq!(partial[0].signal_count, 2);
    assert_eq!(partial[0].collapsed_running_updates, 1);
}

#[test]
fn turn_worker_and_source_scopes_stay_separate() {
    let rows = [
        row("base-start", 0, 10, "running"),
        row("base-end", 0, 11, "completed"),
        with_turn(row("other-turn-start", 0, 12, "running"), "other-turn"),
        with_worker(row("worker-b-start", 0, 13, "running"), Some("worker-b")),
        with_source(
            row("other-source-start", 0, 14, "running"),
            "harness.synthetic-kernel-e02-other",
        ),
        with_session(
            row("other-session-start", 0, 15, "running"),
            "other-session",
        ),
        with_worker(row("workerless-start", 0, 16, "running"), None),
    ];
    let refs: Vec<&Observation> = rows.iter().collect();
    let turns = reduce_turn_lifecycles(&refs, None, false);
    assert_eq!(turns.len(), 6);
    let keys: BTreeSet<_> = turns.iter().map(|turn| turn.key.clone()).collect();
    assert_eq!(keys.len(), 6);

    let base = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "base-start")
        .expect("base turn");
    assert_eq!(base.outcome.state, OutcomeState::Completed);
    let other_turn = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "other-turn-start")
        .expect("other turn");
    assert_eq!(other_turn.key.turn_id, "other-turn");
    let worker_b = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "worker-b-start")
        .expect("worker b");
    assert_eq!(worker_b.key.worker_id.as_deref(), Some("worker-b"));
    let other_source = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "other-source-start")
        .expect("other source");
    assert_eq!(
        other_source.key.source_id.as_str(),
        "harness.synthetic-kernel-e02-other"
    );
    let other_session = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "other-session-start")
        .expect("other session");
    assert_eq!(other_session.key.session_id, "other-session");
    let workerless = turns
        .iter()
        .find(|turn| turn.started().unwrap().fact.event_id == "workerless-start")
        .expect("workerless");
    assert_eq!(workerless.key.worker_id, None);
}

#[test]
fn explicit_transitions_and_late_correction_are_preserved() {
    let rows = [
        row("start", 0, 10, "running"),
        row("pause", 0, 11, "paused"),
        row("resume", 0, 12, "running"),
        row("resume-repeat", 0, 13, "running"),
        with_reason(row("interrupt", 0, 14, "interrupted"), "user_abort"),
        with_reason(row("failure", 0, 15, "failed"), "late_failure"),
        row("completed", 0, 16, "completed"),
    ];
    let refs: Vec<&Observation> = rows.iter().collect();
    let turns = reduce_turn_lifecycles(&refs, None, false);
    assert_eq!(turns.len(), 1);
    assert_eq!(
        kinds(&turns[0]),
        vec![
            TurnTransitionKind::Started,
            TurnTransitionKind::Paused,
            TurnTransitionKind::Resumed,
            TurnTransitionKind::Interrupted,
            TurnTransitionKind::Failed,
            TurnTransitionKind::Completed,
        ]
    );
    assert_eq!(turns[0].collapsed_running_updates, 1);
    assert!(turns[0].transitions.iter().any(|transition| {
        transition.kind == TurnTransitionKind::Interrupted
            && transition.reason_code.as_deref() == Some("user_abort")
    }));
    assert!(turns[0].transitions.iter().any(|transition| {
        transition.kind == TurnTransitionKind::Failed
            && transition.reason_code.as_deref() == Some("late_failure")
    }));
    assert_eq!(turns[0].outcome.state, OutcomeState::Completed);

    let start = row("turn-start", 0, 20, "running");
    let original = row("turn-outcome", 0, 21, "completed");
    let correction = with_reason(row("turn-outcome", 1, 22, "failed"), "late_failure");
    let baseline = reduce_turn_lifecycles(&[&start, &original], None, false);
    assert_eq!(baseline.len(), 1);
    assert_eq!(baseline[0].outcome.state, OutcomeState::Completed);
    assert_eq!(
        kinds(&baseline[0]),
        vec![TurnTransitionKind::Started, TurnTransitionKind::Completed]
    );

    let corrected = reduce_turn_lifecycles(&[&correction, &original, &start], None, false);
    assert_eq!(corrected.len(), 1);
    assert_eq!(corrected[0].outcome.state, OutcomeState::Failed);
    assert_eq!(
        corrected[0].outcome.reason_code.as_deref(),
        Some("late_failure")
    );
    assert_eq!(corrected[0].outcome.fact.revision, 1);
    assert_eq!(corrected[0].signal_count, 2);
    assert_eq!(
        kinds(&corrected[0]),
        vec![TurnTransitionKind::Started, TurnTransitionKind::Failed]
    );
}

#[test]
fn turnless_and_unknown_lifecycle_rows_never_confirm_a_turn() {
    let mut turnless = row("turnless", 0, 10, "running");
    turnless.identity.turn_id = None;
    let unknown = row("unknown", 0, 11, "mystery");
    let valid = row("valid-progress", 0, 12, "running");
    let refs = [&turnless, &unknown, &valid];
    let turns = reduce_turn_lifecycles(&refs, None, false);
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].started().unwrap().fact.event_id, "valid-progress");
    assert_eq!(turns[0].signal_count, 1);
}
