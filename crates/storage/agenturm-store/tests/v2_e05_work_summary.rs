//! Synthetic transaction-level contract tests for E05's isolated v3 fragment.

#[path = "../src/work_summary.rs"]
mod work_summary;

use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, CoverageState, EvidenceCoverage, FactRef, SourceSessionKey,
    SourceSessionSummary, SummaryValue, TaskOrigin, TurnWorkerKey, WORK_SUMMARY_CONTRACT_VERSION,
    WorkActionKind, WorkSummary, WorkSummaryScope, WorkTask,
};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use rusqlite::{Connection, TransactionBehavior};
use work_summary::{
    SCHEMA_FRAGMENT, SCHEMA_OBJECTS, WorkSummaryError, WorkSummaryQuery, WorkSummaryScopeKey,
    WorkSummaryUpdate, apply_summary_update_in, query_work_summaries_in,
};

fn source(value: &str) -> ExtensionId {
    ExtensionId::parse(value).expect("synthetic source ID")
}

fn summary(
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    snapshot_id: Option<ReadSnapshot>,
    watermark: u64,
    label: &str,
) -> WorkSummary {
    let fact = FactRef {
        source_id: source(source_id),
        session_id: Some(session_id.to_owned()),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
        operation_id: None,
        event_id: format!("event-{watermark}"),
        revision: 0,
        observed_at_unix_ns: Some(watermark),
        snapshot_id,
    };
    WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: source(source_id),
                session_id: session_id.to_owned(),
            },
            turn_worker: (worker_id.is_some() || turn_id.is_some()).then(|| TurnWorkerKey {
                worker_id: worker_id.map(str::to_owned),
                turn_id: turn_id.map(str::to_owned),
            }),
            snapshot_id,
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Unknown,
            updated_at_unix_ns: None,
        },
        turn_worker: SummaryValue::Unknown,
        latest_action: SummaryValue::Known(ActionSummary {
            kind: WorkActionKind::Command,
            result: ActionResult::Recorded,
            label: label.to_owned(),
            fact: fact.clone(),
        }),
        pending_request: SummaryValue::Unknown,
        reported_changes: SummaryValue::Unknown,
        verification: SummaryValue::Unknown,
        outcome: SummaryValue::Unknown,
        usage: SummaryValue::Unknown,
        evidence_refs: vec![fact],
        evidence_coverage: EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(watermark),
            snapshot_id,
            reasons: Vec::new(),
        },
    }
}

fn scope(
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummaryScopeKey {
    WorkSummaryScopeKey {
        source_id: source(source_id),
        session_id: session_id.to_owned(),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    }
}

fn query(
    source_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummaryQuery {
    WorkSummaryQuery {
        source_id: source(source_id),
        session_id: session_id.to_owned(),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    }
}

fn open_schema() -> Connection {
    let connection = Connection::open_in_memory().expect("open synthetic E05 database");
    connection
        .execute_batch(SCHEMA_FRAGMENT)
        .expect("install isolated E05 fragment");
    connection
}

fn write(connection: &mut Connection, updates: &[WorkSummaryUpdate]) {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin facade-owned write transaction");
    for update in updates {
        apply_summary_update_in(&tx, update).expect("apply E05 update in transaction");
    }
    tx.commit().expect("facade commits update transaction");
}

fn read(
    connection: &mut Connection,
    query: &WorkSummaryQuery,
    snapshot: ReadSnapshot,
) -> work_summary::WorkSummaryPage {
    let tx = connection
        .transaction()
        .expect("begin facade-owned read fence");
    let page = query_work_summaries_in(&tx, query, snapshot).expect("query pinned E05 summary");
    tx.commit().expect("finish read fence");
    page
}

#[test]
fn v2_e05_schema_fragment_is_module_local_and_has_the_expected_inventory() {
    let connection = open_schema();
    assert_eq!(SCHEMA_OBJECTS.len(), 2);
    assert_eq!(
        SCHEMA_OBJECTS
            .iter()
            .map(|(_, name, _)| *name)
            .collect::<Vec<_>>(),
        [
            "agenturm_work_summaries",
            "agenturm_work_summaries_by_snapshot"
        ]
    );
    let names = connection
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE name LIKE 'agenturm_work_summaries%' ORDER BY name",
        )
        .expect("prepare inventory")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query inventory")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect inventory");
    assert_eq!(
        names,
        [
            "agenturm_work_summaries",
            "agenturm_work_summaries_by_snapshot"
        ]
    );
}

#[test]
fn v2_e05_summary_is_typed_scoped_and_contains_no_private_payload_fields() {
    let mut connection = open_schema();
    let mut rejected = summary(
        "harness.synthetic-e05",
        "same-session",
        Some("worker-a"),
        Some("turn-a"),
        Some(ReadSnapshot::from(7)),
        7,
        "private command sentinel",
    );
    rejected.task = SummaryValue::Known(WorkTask {
        title: Some("private prompt sentinel".to_owned()),
        origin: TaskOrigin::OperatorTask,
        reference: None,
        completed: None,
        archived: None,
    });
    rejected.evidence_refs[0].source_id = source("harness.other-e05");
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin rejected private-text test");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(rejected)),
        Err(WorkSummaryError::ScopeMismatch)
    ));
    drop(tx);
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_work_summaries", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("rejected private-text input was not persisted"),
        0
    );

    let stored = summary(
        "harness.synthetic-e05",
        "same-session",
        Some("worker-a"),
        Some("turn-a"),
        Some(ReadSnapshot::from(7)),
        7,
        "Command",
    );
    write(
        &mut connection,
        &[WorkSummaryUpdate::Upsert(stored.clone())],
    );
    let page = read(
        &mut connection,
        &query(
            "harness.synthetic-e05",
            "same-session",
            Some("worker-a"),
            Some("turn-a"),
        ),
        ReadSnapshot::from(7),
    );
    assert_eq!(page.summaries, [stored.clone()]);
    assert_eq!(page.history_watermark, Some(7));
    assert_eq!(page.coverage, stored.evidence_coverage);

    let json: String = connection
        .query_row(
            "SELECT summary_json FROM agenturm_work_summaries",
            [],
            |row| row.get(0),
        )
        .expect("read serialized typed summary");
    assert!(!json.contains("private prompt sentinel"));
    assert!(!json.contains("private command sentinel"));
    assert!(!json.contains("payload_json"));
    assert!(json.contains("\"evidence_refs\""));
}

#[test]
fn v2_e05_replay_is_idempotent_and_same_watermark_conflict_fails_closed() {
    let mut connection = open_schema();
    let original = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        Some(ReadSnapshot::from(4)),
        4,
        "Recorded action",
    );
    write(
        &mut connection,
        &[WorkSummaryUpdate::Upsert(original.clone())],
    );
    write(
        &mut connection,
        &[WorkSummaryUpdate::Upsert(original.clone())],
    );

    let changed = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        Some(ReadSnapshot::from(4)),
        4,
        "Different neutral action",
    );
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin pinned conflict test");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(changed)),
        Err(WorkSummaryError::PinnedSnapshotConflict)
    ));
    drop(tx);
    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-a", None, None),
            ReadSnapshot::from(4),
        )
        .summaries,
        [original]
    );
}

#[test]
fn v2_e05_same_session_workerless_and_delegated_scopes_are_separate() {
    let mut connection = open_schema();
    let workerless = summary(
        "harness.synthetic-e05",
        "same-session",
        None,
        None,
        Some(ReadSnapshot::from(7)),
        7,
        "Workerless action",
    );
    let delegated = summary(
        "harness.synthetic-e05",
        "same-session",
        Some("worker-a"),
        Some("turn-a"),
        Some(ReadSnapshot::from(7)),
        7,
        "Delegated worker action",
    );
    write(
        &mut connection,
        &[
            WorkSummaryUpdate::Upsert(workerless.clone()),
            WorkSummaryUpdate::Upsert(delegated.clone()),
        ],
    );

    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "same-session", None, None),
            ReadSnapshot::from(7),
        )
        .summaries,
        [workerless]
    );
    assert_eq!(
        read(
            &mut connection,
            &query(
                "harness.synthetic-e05",
                "same-session",
                Some("worker-a"),
                Some("turn-a"),
            ),
            ReadSnapshot::from(7),
        )
        .summaries,
        [delegated]
    );
}

#[test]
fn v2_e05_corrected_scope_updates_share_one_facade_transaction() {
    let mut connection = open_schema();
    let old_a = summary(
        "harness.synthetic-e05",
        "session-a",
        Some("worker-a"),
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Earlier action A",
    );
    let old_b = summary(
        "harness.synthetic-e05",
        "session-b",
        Some("worker-b"),
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Earlier action B",
    );
    write(
        &mut connection,
        &[
            WorkSummaryUpdate::Upsert(old_a.clone()),
            WorkSummaryUpdate::Upsert(old_b.clone()),
        ],
    );

    let corrected_a = summary(
        "harness.synthetic-e05",
        "session-a",
        Some("worker-a"),
        None,
        Some(ReadSnapshot::from(5)),
        5,
        "Corrected action A",
    );
    let corrected_b = summary(
        "harness.synthetic-e05",
        "session-b",
        Some("worker-b"),
        None,
        Some(ReadSnapshot::from(5)),
        5,
        "Corrected action B",
    );
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin one correction transaction");
    apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(corrected_a.clone()))
        .expect("stage correction A");
    apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(corrected_b.clone()))
        .expect("stage correction B");
    tx.commit().expect("commit both affected scopes together");
    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-a", Some("worker-a"), None,),
            ReadSnapshot::from(5),
        )
        .summaries,
        [corrected_a]
    );
    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-b", Some("worker-b"), None,),
            ReadSnapshot::from(5),
        )
        .summaries,
        [corrected_b]
    );
}

#[test]
fn v2_e05_failed_correction_leaves_all_scopes_unchanged_when_facade_rolls_back() {
    let mut connection = open_schema();
    let old_a = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Earlier A",
    );
    let old_b = summary(
        "harness.synthetic-e05",
        "session-b",
        None,
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Earlier B",
    );
    write(
        &mut connection,
        &[
            WorkSummaryUpdate::Upsert(old_a.clone()),
            WorkSummaryUpdate::Upsert(old_b.clone()),
        ],
    );
    let corrected_a = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        Some(ReadSnapshot::from(5)),
        5,
        "Corrected A",
    );
    let mut bad_scope = summary(
        "harness.synthetic-e05",
        "session-b",
        Some("worker-b"),
        None,
        Some(ReadSnapshot::from(5)),
        5,
        "Wrongly scoped B",
    );
    bad_scope.evidence_refs[0].source_id = source("harness.other-e05");
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin correction expected to roll back");
    apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(corrected_a))
        .expect("stage first correction");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(bad_scope)),
        Err(WorkSummaryError::ScopeMismatch)
    ));
    drop(tx);
    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-a", None, None),
            ReadSnapshot::from(3),
        )
        .summaries,
        [old_a]
    );
    assert_eq!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-b", None, None),
            ReadSnapshot::from(3),
        )
        .summaries,
        [old_b]
    );
}

#[test]
fn v2_e05_pinned_query_never_substitutes_current_or_newer_summary() {
    let mut connection = open_schema();
    let current = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        None,
        12,
        "Current action",
    );
    write(&mut connection, &[WorkSummaryUpdate::Upsert(current)]);
    let query = query("harness.synthetic-e05", "session-a", None, None);
    let missing_historical = read(&mut connection, &query, ReadSnapshot::from(7));
    assert!(missing_historical.summaries.is_empty());
    assert_eq!(missing_historical.history_watermark, None);
    assert_eq!(missing_historical.coverage.state, CoverageState::Unknown);

    let too_new = summary(
        "harness.synthetic-e05",
        "session-b",
        None,
        None,
        Some(ReadSnapshot::from(7)),
        8,
        "Impossible future summary",
    );
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin invalid watermark test");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(too_new)),
        Err(WorkSummaryError::Invalid("snapshot watermark"))
    ));
    drop(tx);
}

#[test]
fn v2_e05_current_scope_removal_keeps_watermark_tombstone_against_replay() {
    let mut connection = open_schema();
    let old = summary(
        "harness.synthetic-e05",
        "session-a",
        None,
        None,
        None,
        4,
        "Removed later",
    );
    write(&mut connection, &[WorkSummaryUpdate::Upsert(old.clone())]);
    write(
        &mut connection,
        &[WorkSummaryUpdate::Remove {
            scope: scope("harness.synthetic-e05", "session-a", None, None),
            history_watermark: 6,
        }],
    );
    assert!(
        read(
            &mut connection,
            &query("harness.synthetic-e05", "session-a", None, None),
            ReadSnapshot::from(7),
        )
        .summaries
        .is_empty()
    );
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin stale replay test");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(old)),
        Err(WorkSummaryError::StaleWatermark {
            incoming: 4,
            stored: 6
        })
    ));
    drop(tx);
}

#[test]
fn v2_e05_scope_is_exact_and_stored_payload_integrity_is_checked() {
    let mut connection = open_schema();
    let mut wrong_scope = summary(
        "harness.synthetic-e05",
        "session-a",
        Some("worker-a"),
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Neutral action",
    );
    wrong_scope.evidence_refs[0].source_id = source("harness.other-e05");
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("begin scope validation");
    assert!(matches!(
        apply_summary_update_in(&tx, &WorkSummaryUpdate::Upsert(wrong_scope)),
        Err(WorkSummaryError::ScopeMismatch)
    ));
    drop(tx);
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM agenturm_work_summaries", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("invalid summary was not written"),
        0
    );

    let stored = summary(
        "harness.synthetic-e05",
        "session-a",
        Some("worker-a"),
        None,
        Some(ReadSnapshot::from(3)),
        3,
        "Neutral action",
    );
    write(&mut connection, &[WorkSummaryUpdate::Upsert(stored)]);
    connection
        .execute("UPDATE agenturm_work_summaries SET summary_json='{}'", [])
        .expect("corrupt only synthetic summary payload");
    let tx = connection
        .transaction()
        .expect("begin corrupt payload read fence");
    assert!(matches!(
        query_work_summaries_in(
            &tx,
            &query("harness.synthetic-e05", "session-a", Some("worker-a"), None,),
            ReadSnapshot::from(3),
        ),
        Err(WorkSummaryError::CorruptStoredSummary(
            "summary digest or size does not match"
        ))
    ));
}
