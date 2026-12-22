//! End-to-end lifecycle tests for incremental work-summary persistence.
//! Every file lives in a disposable synthetic directory and is removed on drop.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use agenturm_kernel::ExtensionId;
use agenturm_kernel::work_summary::{ActionResult, SummaryValue, WorkActionKind};

use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CompactStore, ObservationBatch, ObservationIdentity, ObservationKind, StoredObservation,
    StoredScope, WorkSummaryPage, WorkSummaryQuery,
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

fn query_page(
    compact: &CompactStore,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> WorkSummaryPage {
    let source_id = source();
    let query = WorkSummaryQuery {
        source_id: source_id.clone(),
        session_id: session_id.to_owned(),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
    };
    compact
        .query_current_work_summaries(&query, &BTreeSet::from([source_id]))
        .expect("query current work summary")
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

use rusqlite::OptionalExtension;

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
    let (after_first, _) =
        crate::v2_projections::resolve_snapshot(compact.diagnostic_connection(), None)
            .expect("resolve pinned snapshot after first admission");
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
    let query = WorkSummaryQuery {
        source_id: source(),
        session_id: "session-1".to_owned(),
        worker_id: None,
        turn_id: None,
    };
    let allowed = BTreeSet::from([source()]);
    for pinned in [before_first, after_first] {
        let historical = compact
            .query_work_summaries(&query, &allowed, pinned)
            .expect("query pinned historical snapshot");
        assert!(
            historical.summaries.is_empty(),
            "a current summary must never answer an incompatible pinned snapshot"
        );
    }
}

#[test]
fn v2_e05_prune() {
    let (_root, mut compact) = fresh("prune");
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

    compact
        .diagnostic_connection()
        .execute(
            "UPDATE agenturm_retention_state SET cutoff_unix_ns = 100 WHERE singleton = 1",
            [],
        )
        .expect("advance synthetic retention cutoff");

    let hidden = query_page(&compact, "session-1", None, None);
    assert!(
        hidden.summaries.is_empty(),
        "a stale current row cannot be exposed before explicit recheck"
    );
    compact
        .recheck_work_summaries()
        .expect("recheck expired work summary");

    let after_recheck = query_page(&compact, "session-1", None, None);
    assert!(after_recheck.summaries.is_empty());
    // A subsequent refresh at the same history watermark cannot resurrect
    // the expired fact.
    compact
        .recheck_work_summaries()
        .expect("repeat retention recheck");
    let again = query_page(&compact, "session-1", None, None);
    assert!(again.summaries.is_empty());
    let stored = current_summary_json(&compact, "session-1", "", "");
    assert!(
        stored.is_some_and(|(_, json)| json.is_none()),
        "recheck replaces the current row with a tombstone instead of deleting history"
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
    let (_root, mut compact) = fresh("backfill");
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
