use crate::session_evidence::summary::{project_session_operations, project_session_summary};
use agenturm_kernel::operation_lifecycle::{OperationKey, reduce_operations};
use agenturm_kernel::work_summary::{
    ActionResult, ChangeEvidence, FactRef, SummaryValue, WorkActionKind,
};
use agenturm_kernel::{
    ExtensionId, FileChange, FileEdit, McpMethod, Observation, ObservationIdentity,
    ObservationKind, ReadSnapshot,
};
use agenturm_ui::{HomeEvidence, RecordedSession, ReviewVersion};

const SOURCE: &str = "harness.synthetic-e03";
const OTHER_SOURCE: &str = "harness.synthetic-e03-other";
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

#[allow(clippy::too_many_arguments)]
fn tool(
    event_id: &str,
    revision: u32,
    at: u64,
    category: &str,
    result: &str,
    turn_id: &str,
    worker_id: &str,
    operation_id: &str,
) -> Observation {
    let mut row = observation(
        event_id,
        revision,
        at,
        ObservationKind::Tool {
            category: category.into(),
            result: result.into(),
            operation: None,
        },
    );
    row.identity.turn_id = Some(turn_id.into());
    row.identity.worker_id = Some(worker_id.into());
    row.identity.operation_id = Some(operation_id.into());
    row
}

fn with_worker(mut row: Observation, worker_id: Option<&str>) -> Observation {
    row.identity.worker_id = worker_id.map(str::to_owned);
    row
}

fn with_operation(mut row: Observation, operation_id: Option<&str>) -> Observation {
    row.identity.operation_id = operation_id.map(str::to_owned);
    row
}

fn with_source(mut row: Observation, source: &str) -> Observation {
    row.harness_id = ExtensionId::parse(source).unwrap();
    row
}

fn with_scope(
    mut row: Observation,
    turn_id: &str,
    worker_id: &str,
    operation_id: &str,
) -> Observation {
    row.identity.turn_id = Some(turn_id.into());
    row.identity.worker_id = Some(worker_id.into());
    row.identity.operation_id = Some(operation_id.into());
    row
}

fn lifecycle(event_id: &str, at: u64, state: &str, turn_id: &str, worker_id: &str) -> Observation {
    let mut row = observation(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    );
    row.identity.turn_id = Some(turn_id.into());
    row.identity.worker_id = Some(worker_id.into());
    row
}

fn refs(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

fn assert_fact(
    fact: &FactRef,
    event_id: &str,
    revision: u32,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    operation_id: Option<&str>,
    at: u64,
) {
    assert_eq!(fact.source_id.as_str(), SOURCE);
    assert_eq!(fact.session_id.as_deref(), Some(SESSION));
    assert_eq!(fact.worker_id.as_deref(), worker_id);
    assert_eq!(fact.turn_id.as_deref(), turn_id);
    assert_eq!(fact.operation_id.as_deref(), operation_id);
    assert_eq!(fact.event_id, event_id);
    assert_eq!(fact.revision, revision);
    assert_eq!(fact.observed_at_unix_ns, Some(at));
    assert_eq!(fact.snapshot_id, Some(ReadSnapshot::from(1)));
}

#[test]
fn v2_e03_pair() {
    // One explicit start and one matching finish yield one invocation.
    let rows = vec![
        tool(
            "cmd-start",
            0,
            10,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-1",
        ),
        tool(
            "cmd-finish",
            0,
            11,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "call-1",
        ),
    ];
    let evidence = refs(&rows);
    let reduction = reduce_operations(&evidence, Some(ReadSnapshot::from(1)));
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(
        invocation.key,
        OperationKey {
            source_id: ExtensionId::parse(SOURCE).unwrap(),
            session_id: SESSION.into(),
            worker_id: Some(WORKER.into()),
            turn_id: Some(TURN.into()),
            operation_id: "call-1".into(),
        }
    );
    assert_eq!(invocation.kind, WorkActionKind::Command);
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_fact(
        &invocation.start,
        "cmd-start",
        0,
        Some(WORKER),
        Some(TURN),
        Some("call-1"),
        10,
    );
    let finish = invocation.finish.as_ref().expect("paired finish fact");
    assert_fact(
        finish,
        "cmd-finish",
        0,
        Some(WORKER),
        Some(TURN),
        Some("call-1"),
        11,
    );
    assert_eq!(invocation.results.len(), 1);
    assert_eq!(invocation.results[0].result, ActionResult::Succeeded);
    assert!(invocation.failures.is_empty());
    assert_eq!(
        invocation.facts,
        vec![invocation.start.clone(), finish.clone()]
    );
    assert!(reduction.unbound_results.is_empty());
    assert!(reduction.reported_changes.is_empty());

    // Positive control: the session adapter projects the same single call.
    let session = session_record();
    assert_eq!(project_session_operations(&session, &evidence), reduction);
    let summary = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("paired command finish is the latest action");
    };
    assert_eq!(action.kind, WorkActionKind::Command);
    assert_eq!(action.result, ActionResult::Succeeded);
    assert_fact(
        &action.fact,
        "cmd-finish",
        0,
        Some(WORKER),
        Some(TURN),
        Some("call-1"),
        11,
    );
    // Both exact supporting facts are linked in the summary evidence.
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "cmd-start")
    );
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "cmd-finish")
    );

    // A typed MCP result is compatible with the generic MCP start row.
    let mcp_rows = vec![
        tool(
            "mcp-start",
            0,
            12,
            "mcp",
            "started",
            TURN,
            WORKER,
            "call-mcp",
        ),
        {
            let mut row = observation(
                "mcp-finish",
                0,
                13,
                ObservationKind::McpCall {
                    server: Some("github".into()),
                    tool: Some("search_code".into()),
                    method: McpMethod::ToolsCall,
                    duration_ns: None,
                    result: "succeeded".into(),
                },
            );
            row.identity.operation_id = Some("call-mcp".into());
            row
        },
    ];
    let mcp = project_session_operations(&session, &refs(&mcp_rows));
    assert_eq!(mcp.invocations.len(), 1);
    assert_eq!(mcp.invocations[0].kind, WorkActionKind::Mcp);
    assert_eq!(mcp.invocations[0].outcome, ActionResult::Succeeded);
    assert_eq!(
        mcp.invocations[0].finish.as_ref().unwrap().event_id,
        "mcp-finish"
    );
    assert!(mcp.unbound_results.is_empty());

    // Negative control: incompatible shell/file kinds under one operation ID
    // do not become a paired invocation.
    let incompatible = vec![
        tool(
            "mixed-start",
            0,
            20,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-mixed",
        ),
        tool(
            "mixed-finish",
            0,
            21,
            "file",
            "succeeded",
            TURN,
            WORKER,
            "call-mixed",
        ),
    ];
    let mixed = reduce_operations(&refs(&incompatible), Some(ReadSnapshot::from(1)));
    assert_eq!(mixed.invocations.len(), 1);
    assert_eq!(mixed.invocations[0].outcome, ActionResult::Started);
    assert!(mixed.invocations[0].finish.is_none());
    assert_eq!(mixed.unbound_results.len(), 1);
    assert_eq!(mixed.unbound_results[0].fact.event_id, "mixed-finish");
    assert_eq!(mixed.unbound_results[0].result, ActionResult::Succeeded);
}

#[test]
fn v2_e03_orphan() {
    let session = session_record();

    // A finish without a start remains an unassigned result; no invocation
    // and no success are invented.
    let result_only = vec![tool(
        "orphan-result",
        0,
        10,
        "shell",
        "succeeded",
        TURN,
        WORKER,
        "call-orphan",
    )];
    let evidence = refs(&result_only);
    let reduction = reduce_operations(&evidence, Some(ReadSnapshot::from(1)));
    assert!(reduction.invocations.is_empty());
    assert_eq!(reduction.unbound_results.len(), 1);
    let unbound = &reduction.unbound_results[0];
    assert_eq!(unbound.key.as_ref().unwrap().operation_id, "call-orphan");
    assert_eq!(unbound.result, ActionResult::Succeeded);
    assert_fact(
        &unbound.fact,
        "orphan-result",
        0,
        Some(WORKER),
        Some(TURN),
        Some("call-orphan"),
        10,
    );
    let projected = project_session_operations(&session, &evidence);
    assert!(projected.invocations.is_empty());
    assert_eq!(projected.unbound_results.len(), 1);
    assert_eq!(projected.unbound_results[0].fact, unbound.fact);
    assert_eq!(
        summary_operation_refs(&project_session_summary(&session, &evidence, None, false)),
        vec![unbound.fact.clone()]
    );

    // A start without a finish stays Started; it is never success.
    let start_only = vec![tool(
        "orphan-start",
        0,
        11,
        "shell",
        "started",
        TURN,
        WORKER,
        "call-start-only",
    )];
    let reduction = project_session_operations(&session, &refs(&start_only));
    assert!(reduction.unbound_results.is_empty());
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.outcome, ActionResult::Started);
    assert_ne!(invocation.outcome, ActionResult::Succeeded);
    assert!(invocation.finish.is_none());
    assert!(invocation.results.is_empty());
    assert!(invocation.failures.is_empty());
    assert_eq!(invocation.facts, vec![invocation.start.clone()]);

    // Missing operation identity leaves a result unassigned rather than
    // correlating it by session or timestamp alone.
    let missing_identity = vec![
        with_operation(
            tool(
                "missing-start",
                0,
                12,
                "shell",
                "started",
                TURN,
                WORKER,
                "ignored",
            ),
            None,
        ),
        with_operation(
            tool(
                "missing-result",
                0,
                13,
                "shell",
                "succeeded",
                TURN,
                WORKER,
                "ignored",
            ),
            None,
        ),
    ];
    let reduction = project_session_operations(&session, &refs(&missing_identity));
    assert!(reduction.invocations.is_empty());
    assert_eq!(reduction.unbound_results.len(), 1);
    assert!(reduction.unbound_results[0].key.is_none());
    assert_eq!(reduction.unbound_results[0].fact.event_id, "missing-result");
    assert_eq!(reduction.unbound_results[0].result, ActionResult::Succeeded);

    // Positive control: adding the matching start to the same finish pairs.
    let paired = vec![
        tool(
            "pair-start",
            0,
            14,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-pair",
        ),
        tool(
            "pair-finish",
            0,
            15,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "call-pair",
        ),
    ];
    let paired = project_session_operations(&session, &refs(&paired));
    assert_eq!(paired.invocations.len(), 1);
    assert_eq!(paired.invocations[0].outcome, ActionResult::Succeeded);
    assert!(paired.unbound_results.is_empty());
}

fn summary_operation_refs(summary: &agenturm_kernel::work_summary::WorkSummary) -> Vec<FactRef> {
    summary
        .evidence_refs
        .iter()
        .filter(|fact| fact.operation_id.is_some())
        .cloned()
        .collect()
}

#[test]
fn v2_e03_reuse() {
    let session = session_record();
    // The same operation ID is reused for a failed attempt and a later retry.
    let rows = vec![
        tool(
            "cycle-1-start",
            0,
            10,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-reuse",
        ),
        tool(
            "cycle-1-fail",
            0,
            11,
            "shell",
            "failed",
            TURN,
            WORKER,
            "call-reuse",
        ),
        tool(
            "cycle-2-start",
            0,
            12,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-reuse",
        ),
        tool(
            "cycle-2-ok",
            0,
            13,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "call-reuse",
        ),
    ];
    let evidence = refs(&rows);
    let reduction = project_session_operations(&session, &evidence);
    assert_eq!(reduction.invocations.len(), 2);
    assert!(reduction.unbound_results.is_empty());
    let first = &reduction.invocations[0];
    let second = &reduction.invocations[1];
    assert_eq!(first.key, second.key);
    assert_eq!(first.key.operation_id, "call-reuse");
    assert_eq!(first.start.event_id, "cycle-1-start");
    assert_eq!(first.finish.as_ref().unwrap().event_id, "cycle-1-fail");
    assert_eq!(first.outcome, ActionResult::Failed);
    assert_eq!(first.failures.len(), 1);
    assert_eq!(first.failures[0].event_id, "cycle-1-fail");
    assert_eq!(first.results.len(), 1);
    assert_eq!(second.start.event_id, "cycle-2-start");
    assert_eq!(second.finish.as_ref().unwrap().event_id, "cycle-2-ok");
    assert_eq!(second.outcome, ActionResult::Succeeded);
    assert!(second.failures.is_empty());
    assert_eq!(second.results.len(), 1);

    // The earlier failure stays visible in summary evidence after later success.
    let summary = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(action) = &summary.latest_action else {
        panic!("latest retry result is the latest action");
    };
    assert_eq!(action.result, ActionResult::Succeeded);
    assert_eq!(action.fact.event_id, "cycle-2-ok");
    for event_id in [
        "cycle-1-start",
        "cycle-1-fail",
        "cycle-2-start",
        "cycle-2-ok",
    ] {
        assert!(
            summary
                .evidence_refs
                .iter()
                .any(|fact| fact.event_id == event_id),
            "missing supporting fact {event_id}"
        );
    }

    // Repeated start with no finished first cycle still splits the cycles.
    let repeated_starts = vec![
        tool(
            "first-start",
            0,
            20,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-starts",
        ),
        tool(
            "second-start",
            0,
            21,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-starts",
        ),
        tool(
            "second-finish",
            0,
            22,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "call-starts",
        ),
    ];
    let reduction = project_session_operations(&session, &refs(&repeated_starts));
    assert_eq!(reduction.invocations.len(), 2);
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Started);
    assert!(reduction.invocations[0].finish.is_none());
    assert_eq!(reduction.invocations[1].outcome, ActionResult::Succeeded);
    assert_eq!(reduction.invocations[1].start.event_id, "second-start");

    // Positive/negative control within one proven cycle: failure remains in
    // results/failures even after a later success result, without fabricating
    // another invocation.
    let same_cycle = vec![
        tool(
            "single-start",
            0,
            30,
            "shell",
            "started",
            TURN,
            WORKER,
            "call-single",
        ),
        tool(
            "single-fail",
            0,
            31,
            "shell",
            "failed",
            TURN,
            WORKER,
            "call-single",
        ),
        tool(
            "single-ok",
            0,
            32,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "call-single",
        ),
    ];
    let reduction = project_session_operations(&session, &refs(&same_cycle));
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_eq!(invocation.results.len(), 2);
    assert_eq!(invocation.results[0].result, ActionResult::Failed);
    assert_eq!(invocation.results[1].result, ActionResult::Succeeded);
    assert_eq!(invocation.failures.len(), 1);
    assert_eq!(invocation.failures[0].event_id, "single-fail");
    assert_eq!(invocation.finish.as_ref().unwrap().event_id, "single-ok");
}

#[test]
fn v2_e03_parallel() {
    let session = session_record();
    // Parallel workers sharing source, session, turn and operation ID never
    // merge, even with interleaved timestamps.
    let rows = vec![
        tool(
            "worker-a-start",
            0,
            10,
            "shell",
            "started",
            TURN,
            "worker-a",
            "shared-op",
        ),
        tool(
            "worker-b-start",
            0,
            11,
            "shell",
            "started",
            TURN,
            "worker-b",
            "shared-op",
        ),
        tool(
            "worker-a-finish",
            0,
            12,
            "shell",
            "succeeded",
            TURN,
            "worker-a",
            "shared-op",
        ),
        tool(
            "worker-b-finish",
            0,
            13,
            "shell",
            "failed",
            TURN,
            "worker-b",
            "shared-op",
        ),
    ];
    let evidence = refs(&rows);
    let reduction = project_session_operations(&session, &evidence);
    assert_eq!(reduction.invocations.len(), 2);
    assert!(reduction.unbound_results.is_empty());
    let worker_a = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.as_deref() == Some("worker-a"))
        .expect("worker-a invocation");
    assert_eq!(worker_a.outcome, ActionResult::Succeeded);
    assert_eq!(worker_a.start.event_id, "worker-a-start");
    assert_eq!(
        worker_a.finish.as_ref().unwrap().event_id,
        "worker-a-finish"
    );
    let worker_b = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.as_deref() == Some("worker-b"))
        .expect("worker-b invocation");
    assert_eq!(worker_b.outcome, ActionResult::Failed);
    assert_eq!(worker_b.start.event_id, "worker-b-start");
    assert_eq!(
        worker_b.finish.as_ref().unwrap().event_id,
        "worker-b-finish"
    );
    assert_eq!(worker_b.failures[0].event_id, "worker-b-finish");

    // Source collisions never merge through a shared session and turn.
    let source_rows = vec![
        tool(
            "source-a-start",
            0,
            20,
            "shell",
            "started",
            TURN,
            WORKER,
            "shared-op",
        ),
        with_source(
            tool(
                "source-b-start",
                0,
                21,
                "shell",
                "started",
                TURN,
                WORKER,
                "shared-op",
            ),
            OTHER_SOURCE,
        ),
        tool(
            "source-a-finish",
            0,
            22,
            "shell",
            "succeeded",
            TURN,
            WORKER,
            "shared-op",
        ),
        with_source(
            tool(
                "source-b-finish",
                0,
                23,
                "shell",
                "failed",
                TURN,
                WORKER,
                "shared-op",
            ),
            OTHER_SOURCE,
        ),
    ];
    let reduction = reduce_operations(&refs(&source_rows), Some(ReadSnapshot::from(1)));
    assert_eq!(reduction.invocations.len(), 2);
    let source_a = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.source_id.as_str() == SOURCE)
        .expect("source a invocation");
    assert_eq!(source_a.outcome, ActionResult::Succeeded);
    assert_eq!(
        source_a.finish.as_ref().unwrap().event_id,
        "source-a-finish"
    );
    let source_b = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.source_id.as_str() == OTHER_SOURCE)
        .expect("source b invocation");
    assert_eq!(source_b.outcome, ActionResult::Failed);
    assert_eq!(
        source_b.finish.as_ref().unwrap().event_id,
        "source-b-finish"
    );

    // Exact turn identity: a turn-2 result never attaches to a turn-1 start.
    let turn_mismatch = vec![
        tool(
            "turn-1-start",
            0,
            30,
            "shell",
            "started",
            "turn-1",
            WORKER,
            "call-turn",
        ),
        tool(
            "turn-2-result",
            0,
            31,
            "shell",
            "succeeded",
            "turn-2",
            WORKER,
            "call-turn",
        ),
    ];
    let reduction = project_session_operations(&session, &refs(&turn_mismatch));
    assert_eq!(reduction.invocations.len(), 1);
    assert_eq!(
        reduction.invocations[0].key.turn_id.as_deref(),
        Some("turn-1")
    );
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Started);
    assert!(reduction.invocations[0].finish.is_none());
    assert_eq!(reduction.unbound_results.len(), 1);
    assert_eq!(reduction.unbound_results[0].fact.event_id, "turn-2-result");
    assert_eq!(
        reduction.unbound_results[0]
            .key
            .as_ref()
            .unwrap()
            .turn_id
            .as_deref(),
        Some("turn-2")
    );

    // Missing worker and named worker scopes stay distinct.
    let missing_worker = vec![
        with_worker(
            tool(
                "named-start",
                0,
                40,
                "shell",
                "started",
                TURN,
                WORKER,
                "call-worker",
            ),
            Some(WORKER),
        ),
        with_worker(
            tool(
                "workerless-result",
                0,
                41,
                "shell",
                "succeeded",
                TURN,
                WORKER,
                "call-worker",
            ),
            None,
        ),
        with_worker(
            tool(
                "workerless-start",
                0,
                42,
                "shell",
                "started",
                TURN,
                WORKER,
                "call-worker",
            ),
            None,
        ),
        with_worker(
            tool(
                "workerless-finish",
                0,
                43,
                "shell",
                "succeeded",
                TURN,
                WORKER,
                "call-worker",
            ),
            None,
        ),
    ];
    let reduction = project_session_operations(&session, &refs(&missing_worker));
    assert_eq!(reduction.invocations.len(), 2);
    let named = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.is_some())
        .expect("named worker invocation");
    assert_eq!(named.outcome, ActionResult::Started);
    assert!(named.finish.is_none());
    let workerless = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.is_none())
        .expect("workerless invocation");
    assert_eq!(workerless.outcome, ActionResult::Succeeded);
    assert_eq!(
        workerless.finish.as_ref().unwrap().event_id,
        "workerless-finish"
    );
    assert_eq!(reduction.unbound_results.len(), 1);
    assert_eq!(
        reduction.unbound_results[0].fact.event_id,
        "workerless-result"
    );
    assert!(
        reduction.unbound_results[0]
            .key
            .as_ref()
            .unwrap()
            .worker_id
            .is_none()
    );

    // Positive control: explicitly matching identity still pairs, so the
    // separation is caused by identity differences rather than rejection.
    let matched = vec![
        tool(
            "matched-start",
            0,
            50,
            "shell",
            "started",
            "turn-1",
            "worker-a",
            "shared-op",
        ),
        tool(
            "matched-finish",
            0,
            51,
            "shell",
            "succeeded",
            "turn-1",
            "worker-a",
            "shared-op",
        ),
    ];
    let married = project_session_operations(&session, &refs(&matched));
    assert_eq!(married.invocations.len(), 1);
    assert_eq!(married.invocations[0].outcome, ActionResult::Succeeded);
    assert!(married.unbound_results.is_empty());
}

#[test]
fn v2_e03_edit() {
    let session = session_record();
    let mut edit = observation(
        "edit-fact",
        0,
        10,
        ObservationKind::FileEdit(FileEdit {
            added: 2,
            updated: 1,
            ..FileEdit::default()
        }),
    );
    edit.identity.operation_id = Some("edit-op".into());
    let mut target = observation(
        "target-fact",
        0,
        11,
        ObservationKind::FileChange(FileChange {
            files: 3,
            digest: "a".repeat(64),
        }),
    );
    target.identity.operation_id = Some("target-op".into());
    let rows = vec![
        edit.clone(),
        target.clone(),
        tool(
            "file-start",
            0,
            12,
            "file",
            "started",
            TURN,
            WORKER,
            "file-op",
        ),
        tool(
            "file-finish",
            0,
            13,
            "file",
            "succeeded",
            TURN,
            WORKER,
            "file-op",
        ),
    ];
    let evidence = refs(&rows);
    let reduction = project_session_operations(&session, &evidence);

    // Reported edit evidence carries counts, reported target evidence carries
    // a target count, and file tool evidence is only an attempted operation.
    assert_eq!(reduction.reported_changes.len(), 4);
    let edit_record = &reduction.reported_changes[0];
    assert_eq!(edit_record.evidence, ChangeEvidence::ReportedEdit);
    assert_eq!(edit_record.added, SummaryValue::Known(2));
    assert_eq!(edit_record.updated, SummaryValue::Known(1));
    assert_eq!(edit_record.deleted, SummaryValue::Known(0));
    assert_eq!(edit_record.moved, SummaryValue::Known(0));
    assert_eq!(edit_record.files, SummaryValue::NotApplicable);
    assert_fact(
        &edit_record.fact,
        "edit-fact",
        0,
        Some(WORKER),
        Some(TURN),
        Some("edit-op"),
        10,
    );

    let target_record = &reduction.reported_changes[1];
    assert_eq!(target_record.evidence, ChangeEvidence::ReportedTarget);
    assert_eq!(target_record.added, SummaryValue::NotApplicable);
    assert_eq!(target_record.updated, SummaryValue::NotApplicable);
    assert_eq!(target_record.deleted, SummaryValue::NotApplicable);
    assert_eq!(target_record.moved, SummaryValue::NotApplicable);
    assert_eq!(target_record.files, SummaryValue::Known(3));
    assert_fact(
        &target_record.fact,
        "target-fact",
        0,
        Some(WORKER),
        Some(TURN),
        Some("target-op"),
        11,
    );
    assert_ne!(target_record.evidence, ChangeEvidence::VerifiedMutation);

    let attempted: Vec<_> = reduction
        .reported_changes
        .iter()
        .filter(|change| change.evidence == ChangeEvidence::AttemptedFileOperation)
        .collect();
    assert_eq!(attempted.len(), 2);
    assert_eq!(attempted[0].fact.event_id, "file-start");
    assert_eq!(attempted[1].fact.event_id, "file-finish");
    for record in &attempted {
        assert_eq!(record.added, SummaryValue::Unknown);
        assert_eq!(record.updated, SummaryValue::Unknown);
        assert_eq!(record.deleted, SummaryValue::Unknown);
        assert_eq!(record.moved, SummaryValue::Unknown);
        assert_eq!(record.files, SummaryValue::Unknown);
    }
    assert!(
        reduction
            .reported_changes
            .iter()
            .all(|change| change.evidence != ChangeEvidence::VerifiedMutation)
    );

    // The file tool start/finish is one attempted operation invocation, not a
    // verified disk mutation.
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.kind, WorkActionKind::FileOperation);
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_eq!(invocation.start.event_id, "file-start");
    assert_eq!(invocation.finish.as_ref().unwrap().event_id, "file-finish");
    assert!(reduction.unbound_results.is_empty());

    // Summary preserves the distinction and never promotes reported target
    // evidence to a successful or verified write.
    let summary = project_session_summary(&session, &evidence, None, false);
    let SummaryValue::Known(changes) = &summary.reported_changes else {
        panic!("file evidence is summarized");
    };
    assert_eq!(changes.records_total, SummaryValue::Known(4));
    assert_eq!(changes.added, SummaryValue::Known(2));
    assert_eq!(changes.updated, SummaryValue::Known(1));
    assert_eq!(changes.deleted, SummaryValue::Known(0));
    assert_eq!(changes.moved, SummaryValue::Known(0));
    assert_eq!(changes.reported_targets, SummaryValue::Known(3));
    assert_eq!(changes.records.len(), 4);
    assert_eq!(
        changes
            .records
            .iter()
            .filter(|record| record.evidence == ChangeEvidence::ReportedEdit)
            .count(),
        1
    );
    assert_eq!(
        changes
            .records
            .iter()
            .filter(|record| record.evidence == ChangeEvidence::ReportedTarget)
            .count(),
        1
    );
    assert_eq!(
        changes
            .records
            .iter()
            .filter(|record| record.evidence == ChangeEvidence::AttemptedFileOperation)
            .count(),
        2
    );
    assert!(
        changes
            .records
            .iter()
            .all(|record| record.evidence != ChangeEvidence::VerifiedMutation)
    );

    // Negative/positive control on a target-only page: the reported target is
    // recorded as evidence, never as a successful command/edit or disk write.
    let target_only = project_session_summary(&session, &[&target], None, false);
    let SummaryValue::Known(target_action) = &target_only.latest_action else {
        panic!("reported target is a recorded action");
    };
    assert_eq!(target_action.kind, WorkActionKind::FileChange);
    assert_eq!(target_action.result, ActionResult::Recorded);
    assert_fact(
        &target_action.fact,
        "target-fact",
        0,
        Some(WORKER),
        Some(TURN),
        Some("target-op"),
        11,
    );
    let SummaryValue::Known(target_changes) = &target_only.reported_changes else {
        panic!("reported target is summarized as evidence");
    };
    assert_eq!(target_changes.added, SummaryValue::Unknown);
    assert_eq!(target_changes.reported_targets, SummaryValue::Known(3));
    assert_eq!(target_changes.records.len(), 1);
    assert_eq!(
        target_changes.records[0].evidence,
        ChangeEvidence::ReportedTarget
    );
    assert_ne!(
        target_changes.records[0].evidence,
        ChangeEvidence::VerifiedMutation
    );

    // Positive control on a reported edit only: counts are known, but the
    // action stays a recorded file-edit report rather than a verified write.
    let edit_only = project_session_summary(&session, &[&edit], None, false);
    let SummaryValue::Known(edit_action) = &edit_only.latest_action else {
        panic!("reported edit is a recorded action");
    };
    assert_eq!(edit_action.kind, WorkActionKind::FileEdit);
    assert_eq!(edit_action.result, ActionResult::Recorded);
    let SummaryValue::Known(edit_changes) = &edit_only.reported_changes else {
        panic!("reported edit is summarized");
    };
    assert_eq!(edit_changes.added, SummaryValue::Known(2));
    assert_eq!(edit_changes.reported_targets, SummaryValue::NotApplicable);
    assert_eq!(
        edit_changes.records[0].evidence,
        ChangeEvidence::ReportedEdit
    );
    assert_ne!(
        edit_changes.records[0].evidence,
        ChangeEvidence::VerifiedMutation
    );
}

#[test]
fn v2_e03_scope_pinned_reported_changes() {
    let mut pinned = session_record();
    pinned.turn_id = Some("turn-1".into());
    pinned.worker_id = Some("worker-a".into());
    let rows = vec![
        with_scope(
            observation(
                "selected-edit",
                0,
                10,
                ObservationKind::FileEdit(FileEdit {
                    added: 2,
                    updated: 1,
                    ..FileEdit::default()
                }),
            ),
            "turn-1",
            "worker-a",
            "edit-selected",
        ),
        with_scope(
            observation(
                "selected-target",
                0,
                11,
                ObservationKind::FileChange(FileChange {
                    files: 3,
                    digest: "a".repeat(64),
                }),
            ),
            "turn-1",
            "worker-a",
            "target-selected",
        ),
        tool(
            "selected-file-start",
            0,
            12,
            "file",
            "started",
            "turn-1",
            "worker-a",
            "file-selected",
        ),
        tool(
            "selected-file-finish",
            0,
            13,
            "file",
            "succeeded",
            "turn-1",
            "worker-a",
            "file-selected",
        ),
        with_scope(
            observation(
                "outside-edit",
                0,
                20,
                ObservationKind::FileEdit(FileEdit {
                    added: 9,
                    updated: 8,
                    deleted: 7,
                    moved: 6,
                }),
            ),
            "turn-2",
            "worker-b",
            "edit-outside",
        ),
        with_scope(
            observation(
                "outside-target",
                0,
                21,
                ObservationKind::FileChange(FileChange {
                    files: 7,
                    digest: "b".repeat(64),
                }),
            ),
            "turn-2",
            "worker-b",
            "target-outside",
        ),
        tool(
            "outside-file-start",
            0,
            22,
            "file",
            "started",
            "turn-2",
            "worker-b",
            "file-outside",
        ),
        tool(
            "outside-file-finish",
            0,
            23,
            "file",
            "succeeded",
            "turn-2",
            "worker-b",
            "file-outside",
        ),
    ];
    let evidence = refs(&rows);
    let summary = project_session_summary(&pinned, &evidence, None, false);
    let SummaryValue::Known(changes) = &summary.reported_changes else {
        panic!("pinned turn file changes are summarized");
    };
    assert_eq!(changes.records_total, SummaryValue::Known(4));
    assert_eq!(changes.added, SummaryValue::Known(2));
    assert_eq!(changes.updated, SummaryValue::Known(1));
    assert_eq!(changes.deleted, SummaryValue::Known(0));
    assert_eq!(changes.moved, SummaryValue::Known(0));
    assert_eq!(changes.reported_targets, SummaryValue::Known(3));
    assert_eq!(changes.records.len(), 4);
    for record in &changes.records {
        assert_eq!(record.fact.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(record.fact.worker_id.as_deref(), Some("worker-a"));
        assert!(
            record.fact.event_id.starts_with("selected-"),
            "out-of-scope change record leaked: {}",
            record.fact.event_id
        );
    }
    assert!(changes.records.iter().any(|record| {
        record.evidence == ChangeEvidence::ReportedEdit && record.fact.event_id == "selected-edit"
    }));
    assert!(changes.records.iter().any(|record| {
        record.evidence == ChangeEvidence::ReportedTarget
            && record.fact.event_id == "selected-target"
    }));
    assert_eq!(
        changes
            .records
            .iter()
            .filter(|record| record.evidence == ChangeEvidence::AttemptedFileOperation)
            .count(),
        2
    );
    let contains = |event_id: &str| {
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == event_id)
    };
    for event_id in [
        "selected-edit",
        "selected-target",
        "selected-file-start",
        "selected-file-finish",
    ] {
        assert!(contains(event_id), "missing selected evidence {event_id}");
    }
    for event_id in [
        "outside-edit",
        "outside-target",
        "outside-file-start",
        "outside-file-finish",
    ] {
        assert!(
            !contains(event_id),
            "out-of-scope evidence leaked into refs: {event_id}"
        );
    }
    assert!(!summary.evidence_refs.is_empty());
    for fact in &summary.evidence_refs {
        assert_eq!(fact.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(fact.worker_id.as_deref(), Some("worker-a"));
    }

    // Positive control: selecting the other pinned scope summarizes its
    // changes and evidence instead, proving the filter is scope-driven.
    let mut pinned_other = pinned.clone();
    pinned_other.turn_id = Some("turn-2".into());
    pinned_other.worker_id = Some("worker-b".into());
    let other = project_session_summary(&pinned_other, &evidence, None, false);
    let SummaryValue::Known(other_changes) = &other.reported_changes else {
        panic!("other pinned scope changes are summarized");
    };
    assert_eq!(other_changes.records_total, SummaryValue::Known(4));
    assert_eq!(other_changes.added, SummaryValue::Known(9));
    assert_eq!(other_changes.updated, SummaryValue::Known(8));
    assert_eq!(other_changes.deleted, SummaryValue::Known(7));
    assert_eq!(other_changes.moved, SummaryValue::Known(6));
    assert_eq!(other_changes.reported_targets, SummaryValue::Known(7));
    assert_eq!(other_changes.records.len(), 4);
    for record in &other_changes.records {
        assert_eq!(record.fact.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(record.fact.worker_id.as_deref(), Some("worker-b"));
        assert!(record.fact.event_id.starts_with("outside-"));
    }
    assert!(
        other
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "outside-edit")
    );
    assert!(
        other
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "selected-edit")
    );
    for fact in &other.evidence_refs {
        assert_eq!(fact.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(fact.worker_id.as_deref(), Some("worker-b"));
    }
}

#[test]
fn v2_e03_scope_parallel_worker_reported_changes() {
    let mut parallel = session_record();
    parallel.worker_id = None;
    parallel.turn_id = Some(TURN.into());
    let rows = vec![
        lifecycle("worker-a-start", 10, "running", TURN, "worker-a"),
        lifecycle("worker-b-start", 11, "running", TURN, "worker-b"),
        with_scope(
            observation(
                "worker-a-edit",
                0,
                12,
                ObservationKind::FileEdit(FileEdit {
                    added: 4,
                    updated: 3,
                    deleted: 2,
                    moved: 1,
                }),
            ),
            TURN,
            "worker-a",
            "edit-a",
        ),
        with_scope(
            observation(
                "worker-a-target",
                0,
                13,
                ObservationKind::FileChange(FileChange {
                    files: 5,
                    digest: "a".repeat(64),
                }),
            ),
            TURN,
            "worker-a",
            "target-a",
        ),
        tool(
            "worker-a-file-start",
            0,
            14,
            "file",
            "started",
            TURN,
            "worker-a",
            "file-a",
        ),
        tool(
            "worker-a-file-finish",
            0,
            15,
            "file",
            "succeeded",
            TURN,
            "worker-a",
            "file-a",
        ),
        with_scope(
            observation(
                "worker-b-edit",
                0,
                20,
                ObservationKind::FileEdit(FileEdit {
                    added: 1,
                    updated: 1,
                    ..FileEdit::default()
                }),
            ),
            TURN,
            "worker-b",
            "edit-b",
        ),
        with_scope(
            observation(
                "worker-b-target",
                0,
                21,
                ObservationKind::FileChange(FileChange {
                    files: 2,
                    digest: "b".repeat(64),
                }),
            ),
            TURN,
            "worker-b",
            "target-b",
        ),
        tool(
            "worker-b-file-start",
            0,
            22,
            "file",
            "started",
            TURN,
            "worker-b",
            "file-b",
        ),
        tool(
            "worker-b-file-finish",
            0,
            23,
            "file",
            "succeeded",
            TURN,
            "worker-b",
            "file-b",
        ),
        lifecycle("zz-worker-a-end", 30, "completed", TURN, "worker-a"),
        lifecycle("aa-worker-b-end", 30, "failed", TURN, "worker-b"),
    ];
    let evidence = refs(&rows);
    // With no pinned worker, deterministic exact-key selection chooses
    // worker-b; worker-a file evidence must not leak into its summary.
    let summary = project_session_summary(&parallel, &evidence, None, false);
    let SummaryValue::Known(changes) = &summary.reported_changes else {
        panic!("selected parallel worker file changes are summarized");
    };
    assert_eq!(changes.records_total, SummaryValue::Known(4));
    assert_eq!(changes.added, SummaryValue::Known(1));
    assert_eq!(changes.updated, SummaryValue::Known(1));
    assert_eq!(changes.deleted, SummaryValue::Known(0));
    assert_eq!(changes.moved, SummaryValue::Known(0));
    assert_eq!(changes.reported_targets, SummaryValue::Known(2));
    assert_eq!(changes.records.len(), 4);
    for record in &changes.records {
        assert_eq!(record.fact.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(record.fact.turn_id.as_deref(), Some(TURN));
        assert!(
            record.fact.event_id.starts_with("worker-b-"),
            "out-of-scope worker change record leaked: {}",
            record.fact.event_id
        );
    }
    assert!(changes.records.iter().any(|record| {
        record.evidence == ChangeEvidence::ReportedEdit && record.fact.event_id == "worker-b-edit"
    }));
    assert!(changes.records.iter().any(|record| {
        record.evidence == ChangeEvidence::ReportedTarget
            && record.fact.event_id == "worker-b-target"
    }));
    assert_eq!(
        changes
            .records
            .iter()
            .filter(|record| record.evidence == ChangeEvidence::AttemptedFileOperation)
            .count(),
        2
    );
    let contains = |event_id: &str| {
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == event_id)
    };
    for event_id in [
        "worker-b-edit",
        "worker-b-target",
        "worker-b-file-start",
        "worker-b-file-finish",
    ] {
        assert!(contains(event_id), "missing selected evidence {event_id}");
    }
    for event_id in [
        "worker-a-edit",
        "worker-a-target",
        "worker-a-file-start",
        "worker-a-file-finish",
    ] {
        assert!(
            !contains(event_id),
            "out-of-scope worker evidence leaked into refs: {event_id}"
        );
    }
    assert!(!summary.evidence_refs.is_empty());
    for fact in &summary.evidence_refs {
        assert_eq!(fact.worker_id.as_deref(), Some("worker-b"));
        assert_eq!(fact.turn_id.as_deref(), Some(TURN));
    }

    // Positive control: pinning worker-a selects its file evidence instead.
    let mut pinned_a = parallel.clone();
    pinned_a.worker_id = Some("worker-a".into());
    let worker_a = project_session_summary(&pinned_a, &evidence, None, false);
    let SummaryValue::Known(changes) = &worker_a.reported_changes else {
        panic!("pinned worker-a file changes are summarized");
    };
    assert_eq!(changes.records_total, SummaryValue::Known(4));
    assert_eq!(changes.added, SummaryValue::Known(4));
    assert_eq!(changes.updated, SummaryValue::Known(3));
    assert_eq!(changes.deleted, SummaryValue::Known(2));
    assert_eq!(changes.moved, SummaryValue::Known(1));
    assert_eq!(changes.reported_targets, SummaryValue::Known(5));
    assert_eq!(changes.records.len(), 4);
    for record in &changes.records {
        assert_eq!(record.fact.worker_id.as_deref(), Some("worker-a"));
        assert!(record.fact.event_id.starts_with("worker-a-"));
    }
    assert!(
        worker_a
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "worker-a-edit")
    );
    assert!(
        worker_a
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "worker-b-edit")
    );
    for fact in &worker_a.evidence_refs {
        assert_eq!(fact.worker_id.as_deref(), Some("worker-a"));
    }
}
