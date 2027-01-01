//! End-to-end lifecycle tests for incremental work-summary persistence.
//! Every file lives in a disposable synthetic directory and is removed on drop.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, CoverageState, EvidenceCoverage, FactRef, SourceSessionKey,
    SourceSessionSummary, SummaryValue, WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind, WorkSummary,
    WorkSummaryScope,
};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CompactCapability, CompactStore, ObservationBatch, ObservationIdentity, ObservationKind,
    StoreError, StoredObservation, StoredScope, WorkSummaryPage, WorkSummaryQuery,
    WorkSummaryScopeKey, WorkSummaryUpdate,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = Path::new("/tmp/opencode").join(format!(
            "agenturm-e05-lifecycle-{label}-{}-{nonce}",
            std::process::id()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&path)
                .expect("create private synthetic test directory");
        }
        #[cfg(not(unix))]
        fs::create_dir(&path).expect("create synthetic test directory");
        Self(path)
    }

    fn database(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn source() -> ExtensionId {
    ExtensionId::parse("fixture.e05.lifecycle").expect("synthetic source ID")
}

fn observation(
    event_id: &str,
    revision: u32,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    observed_at_unix_ns: u64,
    kind: ObservationKind,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: None,
        },
        observed_at_unix_ns,
        kind,
    }
}

fn tool_observation(
    event_id: &str,
    revision: u32,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    observed_at_unix_ns: u64,
    result: &str,
) -> StoredObservation {
    observation(
        event_id,
        revision,
        session_id,
        worker_id,
        turn_id,
        observed_at_unix_ns,
        ObservationKind::Tool {
            category: "shell".to_owned(),
            result: result.to_owned(),
            operation: None,
        },
    )
}

fn batch(next_cursor: &str, observations: Vec<StoredObservation>) -> ObservationBatch {
    ObservationBatch::new_deterministic(source().as_str(), None, next_cursor, observations)
        .expect("build deterministic synthetic batch")
}

fn batch_after(
    expected_cursor: &str,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        source().as_str(),
        Some(expected_cursor.to_owned()),
        next_cursor,
        observations,
    )
    .expect("build deterministic synthetic continuation batch")
}

fn fresh(name: &str) -> (TempRoot, CompactStore) {
    let root = TempRoot::new(name);
    let database = root.database("synthetic.sqlite");
    let compact = CompactStore::create_fresh_v3(&database).expect("create compact format v3");
    (root, compact)
}

fn summary_query(
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummaryQuery {
    WorkSummaryQuery {
        source_id: source(),
        session_id: session_id.to_owned(),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    }
}

fn query_page(
    compact: &CompactStore,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummaryPage {
    let query = summary_query(session_id, worker_id, turn_id);
    compact
        .query_current_work_summaries(&query, &BTreeSet::from([query.source_id.clone()]))
        .expect("query current work summary")
}

fn pinned_action_summary(
    event_id: &str,
    revision: u32,
    session_id: &str,
    observed_at_unix_ns: u64,
    snapshot: ReadSnapshot,
    watermark: u64,
) -> WorkSummary {
    let source_id = source();
    let fact = FactRef {
        source_id: source_id.clone(),
        session_id: Some(session_id.to_owned()),
        worker_id: None,
        turn_id: None,
        operation_id: None,
        event_id: event_id.to_owned(),
        revision,
        observed_at_unix_ns: Some(observed_at_unix_ns),
        snapshot_id: Some(snapshot),
    };
    WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id,
                session_id: session_id.to_owned(),
            },
            turn_worker: None,
            snapshot_id: Some(snapshot),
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
            result: ActionResult::Succeeded,
            label: "pinned first action".to_owned(),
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
            snapshot_id: Some(snapshot),
            reasons: Vec::new(),
        },
    }
}

fn current_summary_json(
    compact: &CompactStore,
    session_id: &str,
    worker_id: &str,
    turn_id: &str,
) -> Option<(i64, Option<String>)> {
    compact
        .diagnostic_connection()
        .query_row(
            "SELECT history_watermark, summary_json FROM agenturm_work_summaries
             WHERE source_id = ?1 AND session_id = ?2 AND worker_id = ?3
               AND turn_id = ?4 AND snapshot_id = ''",
            rusqlite::params![source().as_str(), session_id, worker_id, turn_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .expect("read current summary row")
}

const TEST_RETIREMENT_BOUND: usize = 16;

/// Test-only bounded retirement setup. Compact production retention pruning is
/// not wired on this branch, so E05 tests advance the same persisted retention
/// state a future production prune will publish before calling recheck.
fn retire_observations_for_test(
    compact: &CompactStore,
    cutoff: u64,
    max_rows: usize,
) -> Result<usize, StoreError> {
    let connection = compact.diagnostic_connection();
    let transaction = connection.unchecked_transaction()?;
    let cutoff = i64::try_from(cutoff)
        .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let (current_cutoff, offset): (i64, i64) = transaction.query_row(
        "SELECT cutoff_unix_ns, snapshot_offset FROM agenturm_retention_state WHERE singleton = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if cutoff < current_cutoff {
        return Err(StoreError::Invalid("retention cutoff cannot decrease"));
    }
    if cutoff == current_cutoff {
        transaction.commit()?;
        return Ok(0);
    }
    let fetch_limit = i64::try_from(max_rows)
        .ok()
        .and_then(|limit| limit.checked_add(1))
        .ok_or(StoreError::Invalid(
            "retention test bound exceeds SQLite INTEGER",
        ))?;
    let rows: Vec<(Vec<u8>, String, i64, Vec<u8>)> = transaction
        .prepare(
            "SELECT s.source_id, o.event_id, o.revision, o.event_digest
             FROM agenturm_observations AS o
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             WHERE o.observed_at_unix_ns < ?1
             ORDER BY s.source_id, o.event_id, o.revision
             LIMIT ?2",
        )?
        .query_map(rusqlite::params![cutoff, fetch_limit], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.len() > max_rows {
        return Err(StoreError::Invalid(
            "retention test setup exceeded bounded retirement page",
        ));
    }
    for (source_bytes, event_id, revision, digest) in &rows {
        let source_id = String::from_utf8(source_bytes.clone())
            .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
        transaction.execute(
            "INSERT OR IGNORE INTO agenturm_retired_observations
                (source_id, event_id, revision, event_digest)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![source_id, event_id, revision, digest],
        )?;
        transaction.execute(
            "DELETE FROM agenturm_observations
             WHERE source_key=(SELECT source_key FROM agenturm_v2_source_keys WHERE source_id=CAST(?1 AS BLOB))
               AND event_id=?2 AND revision=?3",
            rusqlite::params![source_id, event_id, revision],
        )?;
    }
    let history: i64 = transaction.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
        [],
        |row| row.get(0),
    )?;
    let eval_exists: bool = transaction.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_schema
             WHERE type = 'table' AND name = 'agenturm_eval_detail_admissions'
         )",
        [],
        |row| row.get(0),
    )?;
    let evaluation = if eval_exists {
        transaction.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_eval_detail_admissions",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let head = history.max(evaluation);
    if head < 0 {
        return Err(StoreError::Invalid("history receipt head is invalid"));
    }
    let new_offset = offset
        .checked_add(1)
        .ok_or(StoreError::Invalid("history snapshot offset is exhausted"))?;
    let barrier = head
        .checked_add(new_offset)
        .ok_or(StoreError::Invalid("history snapshot ID is exhausted"))?;
    transaction.execute(
        "UPDATE agenturm_retention_state
         SET cutoff_unix_ns=?1, snapshot_offset=?2, minimum_snapshot_id=?3
         WHERE singleton=1",
        rusqlite::params![cutoff, new_offset, barrier],
    )?;
    transaction.commit()?;
    Ok(rows.len())
}

#[test]
fn v2_e05_replay() {
    let (_root, mut compact) = fresh("replay");
    let batch = batch(
        "cursor-1",
        vec![tool_observation(
            "event-1",
            0,
            "session-1",
            None,
            None,
            10,
            "succeeded",
        )],
    );
    let first = compact.admit_batch(&batch).expect("first admission");
    assert_eq!(first.inserted(), 1);
    let before = current_summary_json(&compact, "session-1", "", "");
    assert!(before.as_ref().is_some_and(|(_, json)| json.is_some()));
    let page_before = query_page(&compact, "session-1", None, None);
    assert_eq!(page_before.summaries.len(), 1);
    let action_before = match &page_before.summaries[0].latest_action {
        SummaryValue::Known(action) => action.clone(),
        other => panic!("expected known latest action, got {other:?}"),
    };

    let replay = compact.admit_batch(&batch).expect("duplicate batch replay");
    assert!(matches!(replay, AdmissionOutcome::Replay { .. }));
    assert_eq!(replay.inserted(), 0);
    assert_eq!(current_summary_json(&compact, "session-1", "", ""), before);
    let page_after = query_page(&compact, "session-1", None, None);
    assert_eq!(page_after.history_watermark, page_before.history_watermark);
    assert_eq!(page_after.summaries.len(), 1);
    assert_eq!(page_after.summaries[0], page_before.summaries[0]);
    assert_eq!(
        page_after.summaries[0].latest_action,
        SummaryValue::Known(action_before)
    );
}

#[test]
fn v2_e05_correction() {
    let (_root, mut compact) = fresh("correction");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![tool_observation(
                "event-corrected",
                0,
                "session-old",
                None,
                None,
                10,
                "failed",
            )],
        ))
        .expect("admit original scope");
    let old_before = query_page(&compact, "session-old", None, None);
    assert_eq!(old_before.summaries.len(), 1);
    let old_row_before =
        current_summary_json(&compact, "session-old", "", "").expect("old scope row before");
    assert!(old_row_before.1.is_some());

    let correction = compact
        .admit_batch(&batch_after(
            "cursor-1",
            "cursor-2",
            vec![tool_observation(
                "event-corrected",
                1,
                "session-new",
                None,
                None,
                20,
                "succeeded",
            )],
        ))
        .expect("admit corrected identity");
    assert_eq!(correction.inserted(), 1);

    let old_after = query_page(&compact, "session-old", None, None);
    assert!(
        old_after.summaries.is_empty(),
        "old scope must be recomputed and lose the moved correction"
    );
    let old_row_after =
        current_summary_json(&compact, "session-old", "", "").expect("old scope tombstone");
    assert_eq!(
        old_row_after.1, None,
        "correction persists a tombstone for the emptied old scope"
    );
    assert!(
        old_row_after.0 > old_row_before.0,
        "old-scope tombstone advances to the correction watermark"
    );
    let new_after = query_page(&compact, "session-new", None, None);
    assert_eq!(new_after.summaries.len(), 1);
    let action = match &new_after.summaries[0].latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected corrected latest action, got {other:?}"),
    };
    assert_eq!(action.kind, WorkActionKind::Command);
    assert_eq!(action.result, ActionResult::Succeeded);
    assert_eq!(action.fact.event_id, "event-corrected");
    assert_eq!(action.fact.revision, 1);
    assert!(
        new_after.summaries[0]
            .evidence_refs
            .iter()
            .all(|fact| !(fact.event_id == "event-corrected" && fact.revision == 0))
    );
}

#[test]
fn v2_e05_late() {
    let (_root, mut compact) = fresh("late");
    let (before_first, _) =
        crate::v2_projections::resolve_snapshot(compact.diagnostic_connection(), None)
            .expect("resolve snapshot before first admission");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![tool_observation(
                "event-late-arrival",
                0,
                "session-1",
                None,
                None,
                900,
                "succeeded",
            )],
        ))
        .expect("admit later observation first");
    let (after_first, after_first_watermark) =
        crate::v2_projections::resolve_snapshot(compact.diagnostic_connection(), None)
            .expect("resolve pinned snapshot after first admission");
    let pinned = pinned_action_summary(
        "event-late-arrival",
        0,
        "session-1",
        900,
        after_first,
        u64::try_from(after_first_watermark).expect("nonnegative watermark"),
    );
    compact
        .apply_work_summary_updates(&[WorkSummaryUpdate::Upsert(pinned)])
        .expect("apply valid pinned summary before newer admission");
    compact
        .admit_batch(&batch_after(
            "cursor-1",
            "cursor-2",
            vec![tool_observation(
                "event-early-observed",
                0,
                "session-1",
                None,
                None,
                100,
                "failed",
            )],
        ))
        .expect("admit out-of-order event");
    let (after_second, _) =
        crate::v2_projections::resolve_snapshot(compact.diagnostic_connection(), None)
            .expect("resolve snapshot after second admission");

    let page = query_page(&compact, "session-1", None, None);
    assert_eq!(page.summaries.len(), 1);
    let summary = &page.summaries[0];
    let action = match &summary.latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected known latest action, got {other:?}"),
    };
    assert_eq!(action.fact.event_id, "event-late-arrival");
    assert_eq!(action.result, ActionResult::Succeeded);
    assert!(
        summary
            .evidence_refs
            .iter()
            .any(|fact| fact.event_id == "event-early-observed"),
        "out-of-order evidence remains cited"
    );
    let query = summary_query("session-1", None, None);
    let allowed = BTreeSet::from([source()]);
    let before = compact
        .query_work_summaries(&query, &allowed, before_first)
        .expect("query pinned snapshot before first admission");
    assert!(
        before.summaries.is_empty(),
        "a summary pinned after the requested snapshot must never answer it"
    );
    let exact = compact
        .query_work_summaries(&query, &allowed, after_first)
        .expect("query exact pinned historical snapshot");
    assert_eq!(exact.summaries.len(), 1);
    let exact_action = match &exact.summaries[0].latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected pinned historical action, got {other:?}"),
    };
    assert_eq!(exact_action.fact.event_id, "event-late-arrival");
    assert_eq!(exact_action.fact.revision, 0);
    assert_eq!(
        exact.summaries[0].evidence_refs,
        vec![exact_action.fact.clone()]
    );
    let changed = compact
        .query_work_summaries(&query, &allowed, after_second)
        .expect("query changed pinned historical snapshot");
    assert!(
        changed.summaries.is_empty(),
        "an older pinned summary cannot answer once the scope changed"
    );
}

#[test]
fn v2_e05_prune() {
    let (root, mut compact) = fresh("prune");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![observation(
                "event-expiring",
                0,
                "session-1",
                None,
                None,
                50,
                ObservationKind::Activity {
                    category: "synthetic".to_owned(),
                },
            )],
        ))
        .expect("admit fact that retention will retire");
    let before = query_page(&compact, "session-1", None, None);
    assert_eq!(before.summaries.len(), 1);

    let query = summary_query("session-1", None, None);
    let mut reader = Connection::open_with_flags(
        root.database("synthetic.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .expect("open concurrent read-only snapshot");
    let reader_tx = reader
        .transaction()
        .expect("begin concurrent read snapshot");
    let (reader_snapshot, reader_watermark) =
        crate::v2_projections::resolve_snapshot(&reader_tx, None)
            .expect("resolve reader snapshot before prune");
    let reader_before = crate::work_summary::query_current_work_summaries_in(
        &reader_tx,
        &query,
        reader_snapshot,
        reader_watermark,
    )
    .expect("read current summary in concurrent reader snapshot");
    assert_eq!(reader_before.summaries.len(), 1);

    let removed = retire_observations_for_test(&compact, 100, TEST_RETIREMENT_BOUND)
        .expect("retire expired observation through bounded test setup");
    assert_eq!(removed, 1);

    let hidden = query_page(&compact, "session-1", None, None);
    assert!(
        hidden.summaries.is_empty(),
        "a stale current row cannot be exposed before explicit recheck"
    );
    let progress = compact
        .recheck_work_summaries(1)
        .expect("recheck expired work summary");
    assert_eq!(progress.rechecked_scopes, 1);
    assert!(progress.complete);

    let after_recheck = query_page(&compact, "session-1", None, None);
    assert!(after_recheck.summaries.is_empty());
    let reader_after = crate::work_summary::query_current_work_summaries_in(
        &reader_tx,
        &query,
        reader_snapshot,
        reader_watermark,
    )
    .expect("existing reader snapshot remains valid after prune and recheck");
    assert_eq!(
        reader_after.summaries.len(),
        1,
        "an already-open reader keeps its consistent pre-prune snapshot"
    );
    reader_tx
        .commit()
        .expect("finish concurrent reader snapshot");

    let after_reader_commit = query_page(&compact, "session-1", None, None);
    assert!(after_reader_commit.summaries.is_empty());
    // A subsequent refresh at the same history watermark cannot resurrect
    // the expired fact.
    let repeat = compact
        .recheck_work_summaries(1)
        .expect("repeat retention recheck");
    assert_eq!(repeat.rechecked_scopes, 0);
    assert!(repeat.complete);
    let again = query_page(&compact, "session-1", None, None);
    assert!(again.summaries.is_empty());
    let stored = current_summary_json(&compact, "session-1", "", "");
    assert!(
        stored.is_some_and(|(_, json)| json.is_none()),
        "recheck replaces the current row with a tombstone instead of deleting history"
    );
}

#[test]
fn v2_e05_recheck_paging_resumes_after_restart() {
    let (root, mut compact) = fresh("recheck-paging");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![
                observation(
                    "event-expiring-a",
                    0,
                    "session-a",
                    None,
                    None,
                    50,
                    ObservationKind::Activity {
                        category: "synthetic".to_owned(),
                    },
                ),
                observation(
                    "event-expiring-b",
                    0,
                    "session-b",
                    None,
                    None,
                    50,
                    ObservationKind::Activity {
                        category: "synthetic".to_owned(),
                    },
                ),
            ],
        ))
        .expect("admit two scopes that retention will retire");
    let removed = retire_observations_for_test(&compact, 100, TEST_RETIREMENT_BOUND)
        .expect("retire expired observations through bounded test setup");
    assert_eq!(removed, 2);

    assert!(compact.recheck_work_summaries(0).is_err());
    let first = compact
        .recheck_work_summaries(1)
        .expect("first bounded recheck page");
    assert_eq!(first.rechecked_scopes, 1);
    assert!(!first.complete);
    assert_eq!(
        current_summary_json(&compact, "session-a", "", "")
            .expect("first scope row")
            .1,
        None,
        "first ordered scope is tombstoned by the first page"
    );
    assert!(
        current_summary_json(&compact, "session-b", "", "")
            .expect("second scope row")
            .1
            .is_some(),
        "second scope is not revisited until the next page"
    );

    let database = root.database("synthetic.sqlite");
    drop(compact);
    let mut compact = CompactStore::open_existing(&database).expect("reopen interrupted recheck");
    let second = compact
        .recheck_work_summaries(1)
        .expect("resume bounded recheck after restart");
    assert_eq!(second.rechecked_scopes, 1);
    assert!(second.complete);
    assert_eq!(
        current_summary_json(&compact, "session-b", "", "")
            .expect("second scope row")
            .1,
        None
    );
    assert!(
        query_page(&compact, "session-a", None, None)
            .summaries
            .is_empty()
    );
    assert!(
        query_page(&compact, "session-b", None, None)
            .summaries
            .is_empty()
    );
}

#[test]
fn v2_e05_scope() {
    let (_root, mut compact) = fresh("scope");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![
                tool_observation(
                    "event-workerless",
                    0,
                    "session-1",
                    None,
                    None,
                    10,
                    "succeeded",
                ),
                tool_observation(
                    "event-delegated",
                    0,
                    "session-1",
                    Some("worker-1"),
                    Some("turn-1"),
                    20,
                    "failed",
                ),
            ],
        ))
        .expect("admit workerless and delegated facts");

    let workerless = query_page(&compact, "session-1", None, None);
    assert_eq!(workerless.summaries.len(), 1);
    let workerless_action = match &workerless.summaries[0].latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected workerless action, got {other:?}"),
    };
    assert_eq!(workerless_action.fact.event_id, "event-workerless");
    assert!(
        workerless.summaries[0]
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "event-delegated")
    );

    let delegated = query_page(&compact, "session-1", Some("worker-1"), Some("turn-1"));
    assert_eq!(delegated.summaries.len(), 1);
    let delegated_action = match &delegated.summaries[0].latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected delegated action, got {other:?}"),
    };
    assert_eq!(delegated_action.fact.event_id, "event-delegated");
    assert!(
        delegated.summaries[0]
            .evidence_refs
            .iter()
            .all(|fact| fact.event_id != "event-workerless")
    );
    assert_ne!(workerless.summaries[0], delegated.summaries[0]);
}

#[test]
fn v2_e05_incremental() {
    let (_root, mut compact) = fresh("incremental");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![
                tool_observation("event-a1", 0, "session-a", None, None, 10, "succeeded"),
                tool_observation("event-b1", 0, "session-b", None, None, 10, "succeeded"),
            ],
        ))
        .expect("admit initial scopes");
    let row_a_before = current_summary_json(&compact, "session-a", "", "").expect("scope A row");
    let row_b_before = current_summary_json(&compact, "session-b", "", "").expect("scope B row");
    assert!(row_a_before.1.is_some());
    assert!(row_b_before.1.is_some());

    let appended = compact
        .admit_batch(&batch_after(
            "cursor-1",
            "cursor-2",
            vec![tool_observation(
                "event-a2",
                0,
                "session-a",
                None,
                None,
                20,
                "failed",
            )],
        ))
        .expect("append one fact to one scope");
    assert_eq!(appended.inserted(), 1);
    let row_a_after = current_summary_json(&compact, "session-a", "", "").expect("updated scope A");
    let row_b_after =
        current_summary_json(&compact, "session-b", "", "").expect("untouched scope B");
    assert!(row_a_after.0 > row_a_before.0, "affected scope advances");
    assert_ne!(row_a_after.1, row_a_before.1);
    assert_eq!(
        row_b_after, row_b_before,
        "single append must not rewrite unrelated scope summaries"
    );
    let page_a = query_page(&compact, "session-a", None, None);
    assert_eq!(page_a.summaries.len(), 1);
    let action = match &page_a.summaries[0].latest_action {
        SummaryValue::Known(action) => action,
        other => panic!("expected latest incremental action, got {other:?}"),
    };
    assert_eq!(action.fact.event_id, "event-a2");
    assert_eq!(action.result, ActionResult::Failed);
}

#[test]
fn v2_e05_backfill() {
    let (root, mut compact) = fresh("backfill");
    compact
        .admit_batch(&batch(
            "cursor-1",
            vec![
                tool_observation("event-a", 0, "session-a", None, None, 10, "succeeded"),
                tool_observation("event-b", 0, "session-b", None, None, 20, "succeeded"),
            ],
        ))
        .expect("admit two scopes before simulated legacy reopen");
    compact
        .diagnostic_connection()
        .execute(
            "DELETE FROM agenturm_store_meta WHERE key = 'work_summary_backfill_v1'",
            [],
        )
        .expect("simulate legacy file without backfill completion");

    assert!(
        query_page(&compact, "session-a", None, None)
            .summaries
            .is_empty(),
        "current reads stay unavailable until bounded backfill completes"
    );
    assert!(
        compact.backfill_work_summaries(0).is_err(),
        "zero scope budget is rejected"
    );

    let first = compact
        .backfill_work_summaries(1)
        .expect("first restartable backfill page");
    assert_eq!(first.projected_scopes, 1);
    assert!(!first.complete);
    assert!(
        query_page(&compact, "session-a", None, None)
            .summaries
            .is_empty()
            && query_page(&compact, "session-b", None, None)
                .summaries
                .is_empty(),
        "no partial scope is exposed before the captured history end is reached"
    );

    let database = root.database("synthetic.sqlite");
    drop(compact);
    let mut compact =
        CompactStore::open_existing(&database).expect("reopen interrupted backfill store");
    assert!(
        compact.backfill_work_summaries(0).is_err(),
        "invalid budget during recovery preserves the persisted cursor"
    );
    assert!(
        query_page(&compact, "session-a", None, None)
            .summaries
            .is_empty()
            && query_page(&compact, "session-b", None, None)
                .summaries
                .is_empty(),
        "reopened store keeps partial backfill unavailable"
    );

    let second = compact
        .backfill_work_summaries(1)
        .expect("second restartable backfill page");
    assert_eq!(second.projected_scopes, 1);
    assert!(second.complete);
    assert_eq!(
        query_page(&compact, "session-a", None, None)
            .summaries
            .len(),
        1
    );
    assert_eq!(
        query_page(&compact, "session-b", None, None)
            .summaries
            .len(),
        1
    );

    let done = compact
        .backfill_work_summaries(1)
        .expect("completed backfill is idempotent");
    assert_eq!(done.projected_scopes, 0);
    assert!(done.complete);
}

fn assert_work_summary_capability_denied(compact: &mut CompactStore) {
    let source_id = source();
    let query = summary_query("session-1", None, None);
    let allowed = BTreeSet::from([source_id.clone()]);
    let update = WorkSummaryUpdate::Remove {
        scope: WorkSummaryScopeKey {
            source_id,
            session_id: "session-1".to_owned(),
            worker_id: None,
            turn_id: None,
        },
        history_watermark: 1,
    };
    assert!(matches!(
        compact.apply_work_summary_updates(&[update]),
        Err(StoreError::UnsupportedCompactCapability("work summaries"))
    ));
    assert!(matches!(
        compact.backfill_work_summaries(1),
        Err(StoreError::UnsupportedCompactCapability("work summaries"))
    ));
    assert!(matches!(
        compact.recheck_work_summaries(1),
        Err(StoreError::UnsupportedCompactCapability("work summaries"))
    ));
    assert!(matches!(
        compact.query_work_summaries(&query, &allowed, ReadSnapshot::from(0)),
        Err(StoreError::UnsupportedCompactCapability("work summaries"))
    ));
    assert!(matches!(
        compact.query_current_work_summaries(&query, &allowed),
        Err(StoreError::UnsupportedCompactCapability("work summaries"))
    ));
}

fn assert_no_work_summary_writes(compact: &CompactStore) {
    let (summary_table, summary_meta): (i64, i64) = compact
        .diagnostic_connection()
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM sqlite_schema
                 WHERE type = 'table' AND name = 'agenturm_work_summaries'),
                (SELECT COUNT(*) FROM agenturm_store_meta
                 WHERE key IN ('work_summary_backfill_v1', 'work_summary_recheck_v1'))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("inspect work-summary storage after denied operations");
    assert_eq!(
        (summary_table, summary_meta),
        (0, 0),
        "denied capability operations must not create summary storage or progress rows"
    );
}

#[test]
fn v2_e05_capability_denied_on_v1_and_v2_without_writes() {
    let v2_root = TempRoot::new("capability-v2");
    let v2_path = v2_root.database("synthetic.sqlite");
    let mut v2 = CompactStore::create_fresh(&v2_path).expect("create compact format v2");
    assert!(
        !v2.available_capabilities()
            .contains(&CompactCapability::WorkSummaries)
    );
    assert_work_summary_capability_denied(&mut v2);
    assert_no_work_summary_writes(&v2);
    drop(v2);

    let v1_root = TempRoot::new("capability-v1");
    let v1_path = v1_root.database("synthetic.sqlite");
    let v1 = CompactStore::create_fresh(&v1_path).expect("create v1 compatibility fixture");
    v1.diagnostic_connection()
        .execute_batch(
            "DROP TABLE agenturm_telemetry_payloads;
             UPDATE agenturm_store_meta
             SET value = '1'
             WHERE key = 'storage_format_version';",
        )
        .expect("restore exact format-v1 inventory");
    v1.diagnostic_connection()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .expect("checkpoint v1 capability fixture");
    drop(v1);

    let mut v1 = CompactStore::open_existing(&v1_path).expect("open compact format v1");
    assert!(
        !v1.available_capabilities()
            .contains(&CompactCapability::WorkSummaries)
    );
    assert_work_summary_capability_denied(&mut v1);
    assert_no_work_summary_writes(&v1);
}
