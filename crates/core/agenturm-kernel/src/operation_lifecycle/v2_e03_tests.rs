use crate::work_summary::{ActionResult, ChangeEvidence, SummaryValue, WorkActionKind};
use crate::{
    ExtensionId, FileChange, FileEdit, McpMethod, Observation, ObservationIdentity,
    ObservationKind, ReadSnapshot,
};

use super::reduce_operations;

const SOURCE: &str = "harness.synthetic-kernel-e03";
const OTHER_SOURCE: &str = "harness.synthetic-kernel-e03-other";
const SESSION: &str = "kernel-session";
const OTHER_SESSION: &str = "kernel-other-session";
const TURN: &str = "kernel-turn";
const WORKER: &str = "kernel-worker";

fn base(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    identity.operation_id = Some("kernel-op".into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn tool(event_id: &str, at: u64, category: &str, result: &str, operation: &str) -> Observation {
    let mut row = base(
        event_id,
        at,
        ObservationKind::Tool {
            category: category.into(),
            result: result.into(),
            operation: None,
        },
    );
    row.identity.operation_id = Some(operation.into());
    row
}

fn with_operation(mut row: Observation, operation: Option<&str>) -> Observation {
    row.identity.operation_id = operation.map(str::to_owned);
    row
}

fn with_worker(mut row: Observation, worker: Option<&str>) -> Observation {
    row.identity.worker_id = worker.map(str::to_owned);
    row
}

fn with_turn(mut row: Observation, turn: Option<&str>) -> Observation {
    row.identity.turn_id = turn.map(str::to_owned);
    row
}

fn with_session(mut row: Observation, session: Option<&str>) -> Observation {
    row.identity.session_id = session.map(str::to_owned);
    row
}

fn with_source(mut row: Observation, source: &str) -> Observation {
    row.harness_id = ExtensionId::parse(source).unwrap();
    row
}

fn refs(rows: &[Observation]) -> Vec<&Observation> {
    rows.iter().collect()
}

#[test]
fn v2_e03_kernel_pair_exact_identity_and_correction() {
    let rows = vec![
        tool("start", 10, "shell", "started", "call-1"),
        tool("finish", 11, "shell", "succeeded", "call-1"),
    ];
    let reduction = reduce_operations(&refs(&rows), Some(ReadSnapshot::from(1)));
    assert!(reduction.reported_changes.is_empty());
    assert!(reduction.unbound_results.is_empty());
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(
        invocation.key,
        super::OperationKey {
            source_id: ExtensionId::parse(SOURCE).unwrap(),
            session_id: SESSION.into(),
            worker_id: Some(WORKER.into()),
            turn_id: Some(TURN.into()),
            operation_id: "call-1".into(),
        }
    );
    assert_eq!(invocation.kind, WorkActionKind::Command);
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_eq!(invocation.start.event_id, "start");
    assert_eq!(invocation.finish.as_ref().unwrap().event_id, "finish");
    assert_eq!(invocation.results.len(), 1);
    assert_eq!(invocation.results[0].result, ActionResult::Succeeded);
    assert!(invocation.failures.is_empty());
    assert_eq!(invocation.facts.len(), 2);
    assert_eq!(invocation.start.snapshot_id, Some(ReadSnapshot::from(1)));

    // Newest visible revision of one source event wins before pairing.
    let failed = tool("finish", 11, "shell", "failed", "call-1");
    let mut corrected = tool("finish", 12, "shell", "succeeded", "call-1");
    corrected.revision = 1;
    let baseline = reduce_operations(
        &refs(&[rows[0].clone(), failed.clone()]),
        Some(ReadSnapshot::from(1)),
    );
    assert_eq!(baseline.invocations.len(), 1);
    assert_eq!(baseline.invocations[0].outcome, ActionResult::Failed);
    let corrected_reduction = reduce_operations(
        &refs(&[corrected.clone(), rows[0].clone(), failed]),
        Some(ReadSnapshot::from(1)),
    );
    assert_eq!(corrected_reduction.invocations.len(), 1);
    assert_eq!(
        corrected_reduction.invocations[0].outcome,
        ActionResult::Succeeded
    );
    assert_eq!(corrected_reduction.invocations[0].start.revision, 0);
    assert_eq!(
        corrected_reduction.invocations[0]
            .finish
            .as_ref()
            .unwrap()
            .revision,
        1
    );

    // Generic MCP tool start and typed MCP call finish are compatible.
    let mcp_rows = vec![
        tool("mcp-start", 20, "mcp", "started", "call-mcp"),
        base(
            "mcp-finish",
            21,
            ObservationKind::McpCall {
                server: Some("github".into()),
                tool: Some("search_code".into()),
                method: McpMethod::ToolsCall,
                duration_ns: None,
                result: "succeeded".into(),
            },
        ),
    ];
    let mcp_rows: Vec<Observation> = mcp_rows
        .into_iter()
        .map(|row| with_operation(row, Some("call-mcp")))
        .collect();
    let mcp = reduce_operations(&refs(&mcp_rows), None);
    assert_eq!(mcp.invocations.len(), 1);
    assert_eq!(mcp.invocations[0].kind, WorkActionKind::Mcp);
    assert_eq!(mcp.invocations[0].outcome, ActionResult::Succeeded);

    // Incompatible kinds sharing an operation key never pair.
    let incompatible = vec![
        tool("shell-start", 30, "shell", "started", "call-mixed"),
        tool("file-finish", 31, "file", "succeeded", "call-mixed"),
    ];
    let mixed = reduce_operations(&refs(&incompatible), None);
    assert_eq!(mixed.invocations.len(), 1);
    assert_eq!(mixed.invocations[0].outcome, ActionResult::Started);
    assert!(mixed.invocations[0].finish.is_none());
    assert_eq!(mixed.unbound_results.len(), 1);
    assert_eq!(mixed.unbound_results[0].result, ActionResult::Succeeded);
    assert_eq!(mixed.unbound_results[0].kind, WorkActionKind::FileOperation);
}

#[test]
fn v2_e03_kernel_orphans_and_missing_identity_never_invent_success() {
    // Result without start stays unassigned instead of inventing an invocation.
    let result_only = vec![tool("orphan-result", 10, "shell", "succeeded", "call-r")];
    let reduction = reduce_operations(&refs(&result_only), Some(ReadSnapshot::from(1)));
    assert!(reduction.invocations.is_empty());
    assert_eq!(reduction.unbound_results.len(), 1);
    let unbound = &reduction.unbound_results[0];
    assert_eq!(unbound.key.as_ref().unwrap().operation_id, "call-r");
    assert_eq!(unbound.kind, WorkActionKind::Command);
    assert_eq!(unbound.result, ActionResult::Succeeded);
    assert_eq!(unbound.fact.event_id, "orphan-result");

    // Start without finish stays Started and is never upgraded to success.
    let start_only = vec![tool("orphan-start", 11, "shell", "started", "call-s")];
    let reduction = reduce_operations(&refs(&start_only), None);
    assert!(reduction.unbound_results.is_empty());
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.outcome, ActionResult::Started);
    assert_ne!(invocation.outcome, ActionResult::Succeeded);
    assert!(invocation.finish.is_none());
    assert!(invocation.results.is_empty());
    assert!(invocation.failures.is_empty());
    assert_eq!(invocation.facts, vec![invocation.start.clone()]);
    assert_eq!(invocation.start.event_id, "orphan-start");

    // A started operation with an unrecognized result remains unknown.
    let unknown = vec![
        tool("unknown-start", 12, "shell", "started", "call-u"),
        tool("unknown-result", 13, "shell", "mystery", "call-u"),
    ];
    let reduction = reduce_operations(&refs(&unknown), None);
    assert_eq!(reduction.invocations.len(), 1);
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Unknown);
    assert_eq!(
        reduction.invocations[0].finish.as_ref().unwrap().event_id,
        "unknown-result"
    );

    // Missing operation or session identity cannot be assigned to a start.
    let missing_operation = with_operation(
        tool("missing-op-start", 14, "shell", "started", "call-m"),
        None,
    );
    let missing_result = with_operation(
        tool("missing-op-result", 15, "shell", "succeeded", "call-m"),
        None,
    );
    let missing_session = with_session(
        tool("missing-session", 16, "shell", "succeeded", "call-x"),
        None,
    );
    let reduction = reduce_operations(
        &refs(&[missing_operation, missing_result, missing_session]),
        None,
    );
    assert!(reduction.invocations.is_empty());
    assert_eq!(reduction.unbound_results.len(), 2);
    assert!(
        reduction
            .unbound_results
            .iter()
            .all(|result| result.key.is_none())
    );
    assert_eq!(
        reduction.unbound_results[0].fact.event_id,
        "missing-op-result"
    );
    assert_eq!(
        reduction.unbound_results[1].fact.event_id,
        "missing-session"
    );

    // Different operation IDs in one session are never correlated by session
    // identity alone.
    let different_ids = vec![
        tool("start-a", 17, "shell", "started", "call-a"),
        tool("result-b", 18, "shell", "succeeded", "call-b"),
    ];
    let reduction = reduce_operations(&refs(&different_ids), None);
    assert_eq!(reduction.invocations.len(), 1);
    assert_eq!(reduction.invocations[0].key.operation_id, "call-a");
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Started);
    assert_eq!(reduction.unbound_results.len(), 1);
    assert_eq!(
        reduction.unbound_results[0]
            .key
            .as_ref()
            .unwrap()
            .operation_id,
        "call-b"
    );
}

#[test]
fn v2_e03_kernel_reuse_splits_cycles_and_keeps_failures() {
    let rows = vec![
        tool("cycle-1-start", 10, "shell", "started", "call-reuse"),
        tool("cycle-1-fail", 11, "shell", "failed", "call-reuse"),
        tool("cycle-2-start", 12, "shell", "started", "call-reuse"),
        tool("cycle-2-ok", 13, "shell", "succeeded", "call-reuse"),
    ];
    let reduction = reduce_operations(&refs(&rows), None);
    assert_eq!(reduction.invocations.len(), 2);
    assert!(reduction.unbound_results.is_empty());
    let first = &reduction.invocations[0];
    let second = &reduction.invocations[1];
    assert_eq!(first.key, second.key);
    assert_eq!(first.start.event_id, "cycle-1-start");
    assert_eq!(first.finish.as_ref().unwrap().event_id, "cycle-1-fail");
    assert_eq!(first.outcome, ActionResult::Failed);
    assert_eq!(first.failures.len(), 1);
    assert_eq!(first.failures[0].event_id, "cycle-1-fail");
    assert_eq!(second.start.event_id, "cycle-2-start");
    assert_eq!(second.finish.as_ref().unwrap().event_id, "cycle-2-ok");
    assert_eq!(second.outcome, ActionResult::Succeeded);
    assert!(second.failures.is_empty());
    assert_eq!(first.facts.len(), 2);
    assert_eq!(second.facts.len(), 2);

    // Repeated starts without a result still close the earlier cycle.
    let repeated_starts = vec![
        tool("first-start", 20, "shell", "started", "call-starts"),
        tool("second-start", 21, "shell", "started", "call-starts"),
        tool("second-finish", 22, "shell", "succeeded", "call-starts"),
    ];
    let reduction = reduce_operations(&refs(&repeated_starts), None);
    assert_eq!(reduction.invocations.len(), 2);
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Started);
    assert!(reduction.invocations[0].finish.is_none());
    assert_eq!(reduction.invocations[1].outcome, ActionResult::Succeeded);
    assert_eq!(reduction.invocations[1].start.event_id, "second-start");

    // Within one proven cycle, a failure remains visible after later success.
    let mixed_results = vec![
        tool("one-start", 30, "shell", "started", "call-mixed"),
        tool("one-fail", 31, "shell", "failed", "call-mixed"),
        tool("one-ok", 32, "shell", "succeeded", "call-mixed"),
    ];
    let reduction = reduce_operations(&refs(&mixed_results), None);
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_eq!(invocation.results.len(), 2);
    assert_eq!(invocation.results[0].result, ActionResult::Failed);
    assert_eq!(invocation.results[1].result, ActionResult::Succeeded);
    assert_eq!(invocation.failures.len(), 1);
    assert_eq!(invocation.failures[0].event_id, "one-fail");
    assert_eq!(invocation.facts.len(), 3);
}

#[test]
fn v2_e03_kernel_parallel_identity_never_merges() {
    // Workers sharing source, session, turn and operation stay distinct.
    let worker_rows = vec![
        with_worker(
            tool("a-start", 10, "shell", "started", "shared-op"),
            Some("worker-a"),
        ),
        with_worker(
            tool("a-finish", 11, "shell", "succeeded", "shared-op"),
            Some("worker-a"),
        ),
        with_worker(
            tool("b-start", 12, "shell", "started", "shared-op"),
            Some("worker-b"),
        ),
        with_worker(
            tool("b-finish", 13, "shell", "failed", "shared-op"),
            Some("worker-b"),
        ),
    ];
    let reduction = reduce_operations(&refs(&worker_rows), None);
    assert_eq!(reduction.invocations.len(), 2);
    let worker_a = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.as_deref() == Some("worker-a"))
        .expect("worker-a invocation");
    assert_eq!(worker_a.outcome, ActionResult::Succeeded);
    assert_eq!(worker_a.start.event_id, "a-start");
    assert_eq!(worker_a.finish.as_ref().unwrap().event_id, "a-finish");
    let worker_b = reduction
        .invocations
        .iter()
        .find(|invocation| invocation.key.worker_id.as_deref() == Some("worker-b"))
        .expect("worker-b invocation");
    assert_eq!(worker_b.outcome, ActionResult::Failed);
    assert_eq!(worker_b.start.event_id, "b-start");
    assert_eq!(worker_b.finish.as_ref().unwrap().event_id, "b-finish");

    // Sources and sessions sharing everything else stay distinct.
    let source_rows = vec![
        tool("source-a-start", 20, "shell", "started", "shared-op"),
        with_source(
            tool("source-b-start", 21, "shell", "started", "shared-op"),
            OTHER_SOURCE,
        ),
        tool("source-a-finish", 22, "shell", "succeeded", "shared-op"),
        with_source(
            tool("source-b-finish", 23, "shell", "failed", "shared-op"),
            OTHER_SOURCE,
        ),
    ];
    let reduction = reduce_operations(&refs(&source_rows), None);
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

    let session_rows = vec![
        tool("session-a-start", 30, "shell", "started", "shared-op"),
        with_session(
            tool("session-b-start", 31, "shell", "started", "shared-op"),
            Some(OTHER_SESSION),
        ),
        tool("session-a-finish", 32, "shell", "succeeded", "shared-op"),
        with_session(
            tool("session-b-finish", 33, "shell", "failed", "shared-op"),
            Some(OTHER_SESSION),
        ),
    ];
    let reduction = reduce_operations(&refs(&session_rows), None);
    assert_eq!(reduction.invocations.len(), 2);
    assert_eq!(
        reduction
            .invocations
            .iter()
            .find(|invocation| invocation.key.session_id == SESSION)
            .expect("session a invocation")
            .outcome,
        ActionResult::Succeeded
    );
    assert_eq!(
        reduction
            .invocations
            .iter()
            .find(|invocation| invocation.key.session_id == OTHER_SESSION)
            .expect("session b invocation")
            .outcome,
        ActionResult::Failed
    );

    // Turn mismatch never pairs; the matching turn still pairs later.
    let turn_rows = vec![
        tool("turn-1-start", 40, "shell", "started", "call-turn"),
        with_turn(
            tool("turn-2-result", 41, "shell", "succeeded", "call-turn"),
            Some("turn-2"),
        ),
        with_turn(
            tool("turn-1-result", 42, "shell", "succeeded", "call-turn"),
            Some(TURN),
        ),
    ];
    let reduction = reduce_operations(&refs(&turn_rows), None);
    assert_eq!(reduction.invocations.len(), 1);
    assert_eq!(reduction.invocations[0].key.turn_id.as_deref(), Some(TURN));
    assert_eq!(reduction.invocations[0].outcome, ActionResult::Succeeded);
    assert_eq!(
        reduction.invocations[0].finish.as_ref().unwrap().event_id,
        "turn-1-result"
    );
    assert_eq!(reduction.unbound_results.len(), 1);
    assert_eq!(
        reduction.unbound_results[0]
            .key
            .as_ref()
            .unwrap()
            .turn_id
            .as_deref(),
        Some("turn-2")
    );

    // A missing worker field never matches a named worker.
    let workerless_rows = vec![
        with_worker(
            tool("named-start", 50, "shell", "started", "call-workerless"),
            Some(WORKER),
        ),
        with_worker(
            tool(
                "workerless-result",
                51,
                "shell",
                "succeeded",
                "call-workerless",
            ),
            None,
        ),
        with_worker(
            tool(
                "workerless-start",
                52,
                "shell",
                "started",
                "call-workerless",
            ),
            None,
        ),
        with_worker(
            tool(
                "workerless-finish",
                53,
                "shell",
                "succeeded",
                "call-workerless",
            ),
            None,
        ),
    ];
    let reduction = reduce_operations(&refs(&workerless_rows), None);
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
}

#[test]
fn v2_e03_kernel_reported_changes_are_classified_not_verified_writes() {
    let mut edit = base(
        "edit-fact",
        10,
        ObservationKind::FileEdit(FileEdit {
            added: 2,
            updated: 1,
            ..FileEdit::default()
        }),
    );
    edit.identity.operation_id = Some("edit-op".into());
    let mut edit_correction = edit.clone();
    edit_correction.revision = 1;
    edit_correction.observed_at_unix_ns = 11;
    edit_correction.kind = ObservationKind::FileEdit(FileEdit {
        added: 5,
        updated: 1,
        deleted: 1,
        ..FileEdit::default()
    });
    let mut target = base(
        "target-fact",
        12,
        ObservationKind::FileChange(FileChange {
            files: 3,
            digest: "a".repeat(64),
        }),
    );
    target.identity.operation_id = Some("target-op".into());
    let file_start = tool("file-start", 13, "file", "started", "file-op");
    let file_finish = tool("file-finish", 14, "file", "succeeded", "file-op");
    let rows = vec![edit, edit_correction, target, file_start, file_finish];
    let reduction = reduce_operations(&refs(&rows), Some(ReadSnapshot::from(1)));

    // The corrected edit event appears once, not as two reported records.
    assert_eq!(reduction.reported_changes.len(), 4);
    let edit_record = &reduction.reported_changes[0];
    assert_eq!(edit_record.evidence, ChangeEvidence::ReportedEdit);
    assert_eq!(edit_record.added, SummaryValue::Known(5));
    assert_eq!(edit_record.updated, SummaryValue::Known(1));
    assert_eq!(edit_record.deleted, SummaryValue::Known(1));
    assert_eq!(edit_record.moved, SummaryValue::Known(0));
    assert_eq!(edit_record.files, SummaryValue::NotApplicable);
    assert_eq!(edit_record.fact.event_id, "edit-fact");
    assert_eq!(edit_record.fact.revision, 1);

    let target_record = &reduction.reported_changes[1];
    assert_eq!(target_record.evidence, ChangeEvidence::ReportedTarget);
    assert_eq!(target_record.added, SummaryValue::NotApplicable);
    assert_eq!(target_record.updated, SummaryValue::NotApplicable);
    assert_eq!(target_record.deleted, SummaryValue::NotApplicable);
    assert_eq!(target_record.moved, SummaryValue::NotApplicable);
    assert_eq!(target_record.files, SummaryValue::Known(3));
    assert_eq!(target_record.fact.event_id, "target-fact");
    assert_eq!(
        target_record.fact.operation_id.as_deref(),
        Some("target-op")
    );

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

    // The file tool start/finish still forms one confirmed attempted
    // invocation, without promoting it to a verified disk mutation.
    assert_eq!(reduction.invocations.len(), 1);
    let invocation = &reduction.invocations[0];
    assert_eq!(invocation.kind, WorkActionKind::FileOperation);
    assert_eq!(invocation.outcome, ActionResult::Succeeded);
    assert_eq!(invocation.start.event_id, "file-start");
    assert_eq!(invocation.finish.as_ref().unwrap().event_id, "file-finish");
    assert_eq!(invocation.results.len(), 1);
    assert!(reduction.unbound_results.is_empty());
}
