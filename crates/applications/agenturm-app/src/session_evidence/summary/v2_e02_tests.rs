use crate::session_evidence::summary::{project_session_summary, project_session_turn_lifecycles};
use agenturm_kernel::turn_lifecycle::{TurnKey, TurnTransitionKind, reduce_turn_lifecycles};
use agenturm_kernel::work_summary::{
    ActionResult, FactRef, OutcomeState, SummaryValue, WorkActionKind,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ReadSnapshot,
};
use agenturm_ui::{HomeEvidence, RecordedSession, ReviewVersion, WorkAgent, WorkLogAction};

const SOURCE: &str = "harness.synthetic-e02";
const SESSION: &str = "same-session";
const TURN: &str = "same-turn";
const WORKER: &str = "same-worker";

fn session_record() -> RecordedSession {
    RecordedSession {
        harness_id: SOURCE.into(),
        provider_display_name: None,
        session_id: SESSION.into(),
        worker_id: Some(WORKER.into()),
        task_title: None,
        native_context: None,
        project_path: None,
        project_origin: None,
        updated_at_unix_ns: 10,
        snapshot_id: ReadSnapshot::from(1),
        state: None,
        reason: None,
        turn_id: Some(TURN.into()),
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: ReviewVersion {
            receipt_sequence: 7,
            retained_observations: 3,
        },
        reviewed: false,
        review_status_known: false,
        pending_status_known: true,
        history_identity: None,
        pending_requests: Vec::new(),
        home_evidence: HomeEvidence::default(),
    }
}

fn observation(event_id: &str, revision: u32, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn lifecycle(
    event_id: &str,
    revision: u32,
    at: u64,
    state: &str,
    reason_code: Option<&str>,
    turn_id: &str,
    worker_id: Option<&str>,
) -> Observation {
    let mut row = observation(
        event_id,
        revision,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason_code.map(str::to_owned),
        },
    );
    row.identity.turn_id = Some(turn_id.into());
    row.identity.worker_id = worker_id.map(str::to_owned);
    row
}

fn tool(
    event_id: &str,
    at: u64,
    result: &str,
    turn_id: &str,
    worker_id: &str,
    operation_id: &str,
) -> Observation {
    let mut row = observation(
        event_id,
        0,
        at,
        ObservationKind::Tool {
            category: "shell".into(),
            result: result.into(),
            operation: None,
        },
    );
    row.identity.turn_id = Some(turn_id.into());
    row.identity.worker_id = Some(worker_id.into());
    row.identity.operation_id = Some(operation_id.into());
    row
}

fn refs(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

fn assert_fact(
    fact: &FactRef,
    event_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    at: u64,
) {
    assert_eq!(fact.source_id.as_str(), SOURCE);
    assert_eq!(fact.session_id.as_deref(), Some(SESSION));
    assert_eq!(fact.worker_id.as_deref(), worker_id);
    assert_eq!(fact.turn_id.as_deref(), turn_id);
    assert_eq!(fact.event_id, event_id);
    assert_eq!(fact.revision, 0);
    assert_eq!(fact.observed_at_unix_ns, Some(at));
    assert_eq!(fact.snapshot_id, Some(ReadSnapshot::from(1)));
}

#[test]
fn v2_e02_one_turn() {
    // Fixture: user request, running, tool started, running, tool succeeded,
    // running, completed. Three running signals collapse to one start/outcome.
    let rows = vec![
        observation(
            "user-request",
            0,
            10,
            ObservationKind::Message {
                role: "user".into(),
            },
        ),
        lifecycle("turn-start", 0, 11, "running", None, TURN, Some(WORKER)),
        tool("tool-start", 12, "started", TURN, WORKER, "call-1"),
        lifecycle("progress-1", 0, 13, "running", None, TURN, Some(WORKER)),
        tool("tool-finish", 14, "succeeded", TURN, WORKER, "call-1"),
        lifecycle("progress-2", 0, 15, "running", None, TURN, Some(WORKER)),
        lifecycle("turn-end", 0, 16, "completed", None, TURN, Some(WORKER)),
    ];
    let evidence = refs(&rows);
    let turns = reduce_turn_lifecycles(&evidence, Some(ReadSnapshot::from(1)), false);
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
    let kinds: Vec<_> = turn
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![TurnTransitionKind::Started, TurnTransitionKind::Completed]
    );
    assert_eq!(turn.started().unwrap().fact.event_id, "turn-start");
    assert_eq!(turn.outcome.state, OutcomeState::Completed);
    assert_eq!(turn.outcome.fact.event_id, "turn-end");
    // Positive control: the repeated running signals were observed and
    // collapsed, not silently lost.
    assert_eq!(turn.signal_count, 4);
    assert_eq!(turn.collapsed_running_updates, 2);
    // Negative control: no extra start or outcome transition was emitted.
    assert_eq!(
        turn.transitions
            .iter()
            .filter(|transition| transition.kind == TurnTransitionKind::Started)
            .count(),
        1
    );
    assert_eq!(
        turn.transitions
            .iter()
            .filter(|transition| transition.kind.is_terminal())
            .count(),
        1
    );

    // The shared session helper and summary adapter see the same collapse.
    let session = session_record();
    let projected = project_session_turn_lifecycles(&session, &evidence, false);
    assert_eq!(projected, turns);
    let summary = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("recorded completed turn has a confirmed outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_eq!(outcome.fact.event_id, "turn-end");
    let SummaryValue::Known(turn_worker) = &summary.turn_worker else {
        panic!("recorded confirmed turn is summarized");
    };
    assert_eq!(turn_worker.recorded_turns, SummaryValue::Known(1));
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("latest recorded lifecycle transition is summarized");
    };
    assert_eq!(action.kind, WorkActionKind::Lifecycle);
    assert_eq!(action.result, ActionResult::Completed);
    assert_eq!(action.label, "Turn completed");

    // The paired tool start/finish yields one invocation entry, not two.
    let page = crate::session_evidence::work_log::project_session(
        &evidence,
        WorkAgent::new(SOURCE, SESSION),
        ReadSnapshot::from(1),
        false,
    );
    assert_eq!(
        page.entries
            .iter()
            .filter(|entry| entry.action == WorkLogAction::Command)
            .count(),
        1
    );
}

#[test]
fn v2_e02_new_turn() {
    // Distinct turn IDs stay separate even under one source/session/worker.
    let rows = vec![
        lifecycle(
            "turn-1-start",
            0,
            10,
            "running",
            None,
            "turn-1",
            Some(WORKER),
        ),
        lifecycle(
            "turn-1-end",
            0,
            11,
            "completed",
            None,
            "turn-1",
            Some(WORKER),
        ),
        lifecycle(
            "turn-2-start",
            0,
            20,
            "running",
            None,
            "turn-2",
            Some(WORKER),
        ),
        lifecycle(
            "turn-2-end",
            0,
            21,
            "failed",
            Some("synthetic_failure"),
            "turn-2",
            Some(WORKER),
        ),
    ];
    let evidence = refs(&rows);
    let turns = reduce_turn_lifecycles(&evidence, Some(ReadSnapshot::from(1)), false);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].key.turn_id, "turn-1");
    assert_eq!(turns[0].outcome.state, OutcomeState::Completed);
    assert_eq!(turns[0].started().unwrap().fact.event_id, "turn-1-start");
    assert_eq!(turns[1].key.turn_id, "turn-2");
    assert_eq!(turns[1].outcome.state, OutcomeState::Failed);
    assert_eq!(
        turns[1].outcome.reason_code.as_deref(),
        Some("synthetic_failure")
    );
    assert_eq!(turns[1].started().unwrap().fact.event_id, "turn-2-start");
    for turn in &turns {
        assert_eq!(
            turn.transitions
                .iter()
                .filter(|transition| transition.kind == TurnTransitionKind::Started)
                .count(),
            1
        );
    }

    // Positive/negative control: repeated running signals under the same turn
    // ID still collapse to one turn, so separation is keyed by turn identity.
    let same_turn = vec![
        lifecycle("only-start", 0, 30, "running", None, "turn-1", Some(WORKER)),
        lifecycle(
            "only-update",
            0,
            31,
            "running",
            None,
            "turn-1",
            Some(WORKER),
        ),
    ];
    let same = reduce_turn_lifecycles(&refs(&same_turn), None, false);
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].started().unwrap().fact.event_id, "only-start");
    assert_eq!(same[0].collapsed_running_updates, 1);

    // Session-scoped helper keeps both confirmed turns available.
    let session = session_record();
    let projected = project_session_turn_lifecycles(&session, &evidence, false);
    let ids: Vec<_> = projected
        .iter()
        .map(|turn| turn.key.turn_id.as_str())
        .collect();
    assert_eq!(ids, vec!["turn-1", "turn-2"]);
}

#[test]
fn v2_e02_worker() {
    // Parallel workers sharing a session/turn ID never collapse together.
    let rows = vec![
        lifecycle(
            "worker-a-start",
            0,
            10,
            "running",
            None,
            TURN,
            Some("worker-a"),
        ),
        lifecycle(
            "worker-b-start",
            0,
            11,
            "running",
            None,
            TURN,
            Some("worker-b"),
        ),
        lifecycle(
            "worker-a-end",
            0,
            12,
            "completed",
            None,
            TURN,
            Some("worker-a"),
        ),
        lifecycle(
            "worker-b-end",
            0,
            13,
            "failed",
            Some("lab_failure"),
            TURN,
            Some("worker-b"),
        ),
    ];
    let evidence = refs(&rows);
    let turns = reduce_turn_lifecycles(&evidence, None, false);
    assert_eq!(turns.len(), 2);
    let worker_a = turns
        .iter()
        .find(|turn| turn.key.worker_id.as_deref() == Some("worker-a"))
        .expect("worker a turn");
    assert_eq!(worker_a.outcome.state, OutcomeState::Completed);
    assert_eq!(worker_a.started().unwrap().fact.event_id, "worker-a-start");
    let worker_b = turns
        .iter()
        .find(|turn| turn.key.worker_id.as_deref() == Some("worker-b"))
        .expect("worker b turn");
    assert_eq!(worker_b.outcome.state, OutcomeState::Failed);
    assert_eq!(worker_b.started().unwrap().fact.event_id, "worker-b-start");
    assert_eq!(worker_b.outcome.reason_code.as_deref(), Some("lab_failure"));

    // Positive control: two running signals for one worker still collapse.
    let one_worker = vec![
        lifecycle(
            "single-start",
            0,
            20,
            "running",
            None,
            TURN,
            Some("worker-a"),
        ),
        lifecycle(
            "single-update",
            0,
            21,
            "running",
            None,
            TURN,
            Some("worker-a"),
        ),
    ];
    let one = reduce_turn_lifecycles(&refs(&one_worker), None, false);
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].collapsed_running_updates, 1);

    // Negative control: workerless scope and exact source/session stay distinct.
    let mut workerless = lifecycle("workerless-start", 0, 22, "running", None, TURN, None);
    workerless.identity.worker_id = None;
    let mut other_source = lifecycle(
        "other-source-start",
        0,
        23,
        "running",
        None,
        TURN,
        Some("worker-a"),
    );
    other_source.harness_id = ExtensionId::parse("harness.synthetic-e02-other").unwrap();
    let mut other_session = lifecycle(
        "other-session-start",
        0,
        24,
        "running",
        None,
        TURN,
        Some("worker-a"),
    );
    other_session.identity.session_id = Some("other-session".into());
    let mixed = [
        one_worker[0].clone(),
        workerless,
        other_source,
        other_session,
    ];
    let distinct = reduce_turn_lifecycles(&refs(&mixed), None, false);
    assert_eq!(distinct.len(), 4);
    assert_eq!(
        distinct
            .iter()
            .filter(|turn| turn.key.worker_id.is_none())
            .count(),
        1
    );
    assert_eq!(
        distinct
            .iter()
            .filter(|turn| turn.key.source_id.as_str() == "harness.synthetic-e02-other")
            .count(),
        1
    );
    assert_eq!(
        distinct
            .iter()
            .filter(|turn| turn.key.session_id == "other-session")
            .count(),
        1
    );
}

#[test]
fn v2_e02_partial() {
    // Missing initial event: the first visible lifecycle fact is only a
    // running progress signal. On a truncated page it must not become a start.
    let rows = vec![
        lifecycle("progress-1", 0, 20, "running", None, TURN, Some(WORKER)),
        lifecycle("progress-2", 0, 21, "running", None, TURN, Some(WORKER)),
    ];
    let evidence = refs(&rows);

    // Positive control: the same visible page, when complete, confirms the
    // first running signal as the initial start.
    let complete = reduce_turn_lifecycles(&evidence, Some(ReadSnapshot::from(1)), false);
    assert_eq!(complete.len(), 1);
    assert!(complete[0].started().is_some());
    assert_eq!(complete[0].transitions[0].kind, TurnTransitionKind::Started);

    // Negative control: incomplete page only proves progress.
    let partial = reduce_turn_lifecycles(&evidence, Some(ReadSnapshot::from(1)), true);
    assert_eq!(partial.len(), 1);
    assert!(
        partial[0].started().is_none(),
        "a repeated running signal on a truncated page must not fabricate a start"
    );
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

    // The adapter must not surface a fabricated "Turn started" action either.
    let session = session_record();
    let summary = project_session_summary(&session, &evidence, None, true);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("progress still proves the current running outcome");
    };
    assert_eq!(outcome.state, OutcomeState::Running);
    if let SummaryValue::Known(action) = &summary.latest_action {
        assert_ne!(action.label, "Turn started");
        assert_ne!(action.result, ActionResult::Started);
    }
    let SummaryValue::Known(turn_worker) = &summary.turn_worker else {
        panic!("confirmed turn scope is still recorded");
    };
    assert_eq!(turn_worker.recorded_turns, SummaryValue::Partial(1));

    // Negative control with a terminal event later in the same partial page:
    // the explicit completion remains, but no start is invented.
    let with_end = vec![
        rows[0].clone(),
        lifecycle("late-end", 0, 30, "completed", None, TURN, Some(WORKER)),
    ];
    let partial_end = reduce_turn_lifecycles(&refs(&with_end), None, true);
    assert_eq!(partial_end.len(), 1);
    assert!(partial_end[0].started().is_none());
    let kinds: Vec<_> = partial_end[0]
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(kinds, vec![TurnTransitionKind::Completed]);
    assert_eq!(partial_end[0].outcome.state, OutcomeState::Completed);

    // Positive control: the same page complete does confirm the start.
    let complete_end = reduce_turn_lifecycles(&refs(&with_end), None, false);
    assert!(complete_end[0].started().is_some());
    let kinds: Vec<_> = complete_end[0]
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![TurnTransitionKind::Started, TurnTransitionKind::Completed]
    );
}

#[test]
fn v2_e02_late() {
    let start = lifecycle("turn-start", 0, 10, "running", None, TURN, Some(WORKER));
    let original = lifecycle("turn-outcome", 0, 20, "completed", None, TURN, Some(WORKER));
    // A late correction for the same source event identity.
    let correction = lifecycle(
        "turn-outcome",
        1,
        21,
        "failed",
        Some("late_failure"),
        TURN,
        Some(WORKER),
    );

    // Baseline: before the correction the turn completed.
    let baseline = reduce_turn_lifecycles(&refs(&[start.clone(), original.clone()]), None, false);
    assert_eq!(baseline.len(), 1);
    assert_eq!(baseline[0].outcome.state, OutcomeState::Completed);
    let baseline_kinds: Vec<_> = baseline[0]
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(
        baseline_kinds,
        vec![TurnTransitionKind::Started, TurnTransitionKind::Completed]
    );

    // Correction replaces the outcome without adding a turn, start or outcome.
    let corrected = reduce_turn_lifecycles(
        &refs(&[start.clone(), original.clone(), correction.clone()]),
        Some(ReadSnapshot::from(1)),
        false,
    );
    assert_eq!(corrected.len(), 1);
    let turn = &corrected[0];
    assert_eq!(turn.outcome.state, OutcomeState::Failed);
    assert_eq!(turn.outcome.reason_code.as_deref(), Some("late_failure"));
    assert_eq!(turn.outcome.fact.event_id, "turn-outcome");
    assert_eq!(turn.outcome.fact.revision, 1);
    let kinds: Vec<_> = turn
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![TurnTransitionKind::Started, TurnTransitionKind::Failed]
    );
    assert_eq!(turn.started().unwrap().fact.event_id, "turn-start");
    assert_eq!(turn.signal_count, 2);
    assert_eq!(turn.collapsed_running_updates, 0);

    // Revision priority does not depend on input order.
    let reordered = reduce_turn_lifecycles(
        &refs(&[correction.clone(), original.clone(), start.clone()]),
        None,
        false,
    );
    assert_eq!(reordered.len(), 1);
    assert_eq!(reordered[0].outcome.state, OutcomeState::Failed);
    assert_eq!(reordered[0].outcome.fact.revision, 1);

    // Adapter outcome also uses the corrected revision.
    let session = session_record();
    let summary =
        project_session_summary(&session, &refs(&[start, original, correction]), None, false);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("corrected outcome remains known");
    };
    assert_eq!(outcome.state, OutcomeState::Failed);
    assert_eq!(outcome.reason_code.as_deref(), Some("late_failure"));
    assert_eq!(outcome.fact.revision, 1);
}

#[test]
fn v2_e02_transitions() {
    // Positive control: explicit pause/resume stay preserved and are distinct
    // from a fabricated extra start; failure and interruption remain visible.
    let rows = vec![
        lifecycle("start", 0, 10, "running", None, TURN, Some(WORKER)),
        lifecycle("pause-1", 0, 11, "paused", None, TURN, Some(WORKER)),
        lifecycle("running-1", 0, 12, "running", None, TURN, Some(WORKER)),
        lifecycle("running-2", 0, 13, "running", None, TURN, Some(WORKER)),
        lifecycle("pause-2", 0, 14, "paused", None, TURN, Some(WORKER)),
        lifecycle("resume-2", 0, 15, "running", None, TURN, Some(WORKER)),
        lifecycle(
            "interrupted",
            0,
            16,
            "interrupted",
            Some("user_abort"),
            TURN,
            Some(WORKER),
        ),
        lifecycle(
            "failed",
            0,
            17,
            "failed",
            Some("late_failure"),
            TURN,
            Some(WORKER),
        ),
        lifecycle("completed", 0, 18, "completed", None, TURN, Some(WORKER)),
    ];
    let turns = reduce_turn_lifecycles(&refs(&rows), None, false);
    assert_eq!(turns.len(), 1);
    let kinds: Vec<_> = turns[0]
        .transitions
        .iter()
        .map(|transition| transition.kind)
        .collect();
    assert_eq!(
        kinds,
        vec![
            TurnTransitionKind::Started,
            TurnTransitionKind::Paused,
            TurnTransitionKind::Resumed,
            TurnTransitionKind::Paused,
            TurnTransitionKind::Resumed,
            TurnTransitionKind::Interrupted,
            TurnTransitionKind::Failed,
            TurnTransitionKind::Completed,
        ]
    );
    assert_eq!(turns[0].started().unwrap().fact.event_id, "start");
    assert_eq!(turns[0].collapsed_running_updates, 1);
    // Genuine failure/interruption transitions are not hidden by later states.
    assert!(turns[0].transitions.iter().any(|transition| {
        transition.kind == TurnTransitionKind::Interrupted
            && transition.reason_code.as_deref() == Some("user_abort")
    }));
    assert!(turns[0].transitions.iter().any(|transition| {
        transition.kind == TurnTransitionKind::Failed
            && transition.reason_code.as_deref() == Some("late_failure")
    }));
    assert_eq!(turns[0].outcome.state, OutcomeState::Completed);
}

#[test]
fn v2_e02_pinned_turn() {
    // The page contains an older turn-1 and a later turn-2. The session is
    // pinned to turn-1, so outcome, state, latest action and latest evidence
    // must all refer to turn-1 without borrowing turn-2.
    let rows = vec![
        lifecycle(
            "turn-1-start",
            0,
            10,
            "running",
            None,
            "turn-1",
            Some(WORKER),
        ),
        tool(
            "turn-1-tool-start",
            11,
            "started",
            "turn-1",
            WORKER,
            "call-1",
        ),
        tool(
            "turn-1-tool-finish",
            12,
            "succeeded",
            "turn-1",
            WORKER,
            "call-1",
        ),
        lifecycle(
            "turn-1-end",
            0,
            13,
            "completed",
            None,
            "turn-1",
            Some(WORKER),
        ),
        lifecycle(
            "turn-2-start",
            0,
            30,
            "running",
            None,
            "turn-2",
            Some(WORKER),
        ),
        tool("turn-2-tool", 31, "succeeded", "turn-2", WORKER, "call-2"),
        lifecycle(
            "turn-2-end",
            0,
            40,
            "failed",
            Some("late_failure"),
            "turn-2",
            Some(WORKER),
        ),
    ];
    let evidence = refs(&rows);
    let mut session = session_record();
    session.turn_id = Some("turn-1".into());
    // Positive control: both turns are visibly present on the page.
    let turns = project_session_turn_lifecycles(&session, &evidence, false);
    assert_eq!(turns.len(), 2);

    let summary = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("pinned turn outcome is known");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_fact(
        &outcome.fact,
        "turn-1-end",
        Some(WORKER),
        Some("turn-1"),
        13,
    );
    let SummaryValue::Known(turn_worker) = &summary.turn_worker else {
        panic!("pinned turn summary is known");
    };
    assert_eq!(turn_worker.worker_id.as_deref(), Some(WORKER));
    assert_eq!(turn_worker.turn_id.as_deref(), Some("turn-1"));
    let SummaryValue::Known(state) = &turn_worker.state else {
        panic!("pinned turn state is known");
    };
    assert_eq!(state.state, "completed");
    let SummaryValue::Known(latest_evidence) = &turn_worker.latest_evidence else {
        panic!("pinned turn latest evidence is known");
    };
    assert_fact(
        latest_evidence,
        "turn-1-end",
        Some(WORKER),
        Some("turn-1"),
        13,
    );
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("pinned turn latest action is known");
    };
    assert_eq!(action.label, "Turn completed");
    assert_fact(&action.fact, "turn-1-end", Some(WORKER), Some("turn-1"), 13);
    assert!(!summary.evidence_refs.is_empty());
    for fact in &summary.evidence_refs {
        assert_eq!(fact.source_id.as_str(), SOURCE);
        assert_eq!(fact.session_id.as_deref(), Some(SESSION));
        assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
        assert_eq!(fact.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(fact.revision, 0);
        assert_eq!(fact.snapshot_id, Some(ReadSnapshot::from(1)));
        let expected_at = match fact.event_id.as_str() {
            "turn-1-start" => 10,
            "turn-1-tool-start" => 11,
            "turn-1-tool-finish" => 12,
            "turn-1-end" => 13,
            other => panic!("unexpected cross-turn evidence ref: {other}"),
        };
        assert_eq!(fact.observed_at_unix_ns, Some(expected_at));
    }

    // Negative control: pinning the same session to turn-2 returns turn-2's
    // evidence instead, proving the assertions are not vacuous.
    session.turn_id = Some("turn-2".into());
    let turn_two = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(outcome) = &turn_two.outcome else {
        panic!("turn-2 outcome is known");
    };
    assert_eq!(outcome.state, OutcomeState::Failed);
    assert_fact(
        &outcome.fact,
        "turn-2-end",
        Some(WORKER),
        Some("turn-2"),
        40,
    );
    let SummaryValue::Known(turn_worker) = &turn_two.turn_worker else {
        panic!("turn-2 summary is known");
    };
    let SummaryValue::Known(latest_evidence) = &turn_worker.latest_evidence else {
        panic!("turn-2 latest evidence is known");
    };
    assert_fact(
        latest_evidence,
        "turn-2-end",
        Some(WORKER),
        Some("turn-2"),
        40,
    );
    for fact in &turn_two.evidence_refs {
        assert_eq!(fact.turn_id.as_deref(), Some("turn-2"));
        assert_ne!(fact.event_id, "turn-1-end");
    }
}

#[test]
fn v2_e02_parallel_worker_scope() {
    // Parallel workers share one turn ID and even the same last timestamp.
    // Without session.worker_id selection is deterministic (exact TurnKey
    // tie-break chooses worker-b), and outcome/state/latest action/evidence
    // must not mix worker-a facts into the selected worker-b scope.
    let rows = vec![
        lifecycle(
            "worker-a-start",
            0,
            10,
            "running",
            None,
            TURN,
            Some("worker-a"),
        ),
        lifecycle(
            "zz-worker-a-end",
            0,
            20,
            "completed",
            None,
            TURN,
            Some("worker-a"),
        ),
        lifecycle(
            "worker-b-start",
            0,
            11,
            "running",
            None,
            TURN,
            Some("worker-b"),
        ),
        lifecycle(
            "aa-worker-b-end",
            0,
            20,
            "failed",
            Some("lab_failure"),
            TURN,
            Some("worker-b"),
        ),
    ];
    let evidence = refs(&rows);
    let mut session = session_record();
    session.worker_id = None;
    session.turn_id = Some(TURN.into());
    let turns = project_session_turn_lifecycles(&session, &evidence, false);
    assert_eq!(turns.len(), 2);

    let summary = project_session_summary(&session, &evidence, None, false);
    // Deterministic repeated projection.
    assert_eq!(
        summary,
        project_session_summary(&session, &evidence, None, false)
    );
    let SummaryValue::Known(outcome) = &summary.outcome else {
        panic!("selected worker outcome is known");
    };
    assert_eq!(outcome.state, OutcomeState::Failed);
    assert_fact(
        &outcome.fact,
        "aa-worker-b-end",
        Some("worker-b"),
        Some(TURN),
        20,
    );
    let SummaryValue::Known(turn_worker) = &summary.turn_worker else {
        panic!("selected worker summary is known");
    };
    assert_eq!(turn_worker.worker_id.as_deref(), Some("worker-b"));
    assert_eq!(turn_worker.turn_id.as_deref(), Some(TURN));
    let SummaryValue::Known(state) = &turn_worker.state else {
        panic!("selected worker state is known");
    };
    assert_eq!(state.state, "failed");
    assert_eq!(state.reason_code.as_deref(), Some("lab_failure"));
    let SummaryValue::Known(latest_evidence) = &turn_worker.latest_evidence else {
        panic!("selected worker latest evidence is known");
    };
    assert_fact(
        latest_evidence,
        "aa-worker-b-end",
        Some("worker-b"),
        Some(TURN),
        20,
    );
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("selected worker latest action is known");
    };
    assert_eq!(action.label, "Turn failed");
    assert_fact(
        &action.fact,
        "aa-worker-b-end",
        Some("worker-b"),
        Some(TURN),
        20,
    );
    assert!(!summary.evidence_refs.is_empty());
    for fact in &summary.evidence_refs {
        assert_eq!(fact.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(fact.turn_id.as_deref(), Some(TURN));
        assert_ne!(fact.event_id, "zz-worker-a-end");
    }

    // Positive control: explicitly pinning worker-a selects worker-a cleanly.
    session.worker_id = Some("worker-a".into());
    let worker_a = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(outcome) = &worker_a.outcome else {
        panic!("worker-a outcome is known");
    };
    assert_eq!(outcome.state, OutcomeState::Completed);
    assert_fact(
        &outcome.fact,
        "zz-worker-a-end",
        Some("worker-a"),
        Some(TURN),
        20,
    );
    let SummaryValue::Known(turn_worker) = &worker_a.turn_worker else {
        panic!("worker-a summary is known");
    };
    assert_eq!(turn_worker.worker_id.as_deref(), Some("worker-a"));
    let SummaryValue::Known(latest_evidence) = &turn_worker.latest_evidence else {
        panic!("worker-a latest evidence is known");
    };
    assert_fact(
        latest_evidence,
        "zz-worker-a-end",
        Some("worker-a"),
        Some(TURN),
        20,
    );
    for fact in &worker_a.evidence_refs {
        assert_eq!(fact.worker_id.as_deref(), Some("worker-a"));
        assert_ne!(fact.event_id, "aa-worker-b-end");
    }
}
