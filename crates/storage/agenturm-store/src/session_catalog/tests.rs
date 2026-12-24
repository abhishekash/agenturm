use super::*;
use crate::{
    CommitOutcome, CompactStore, ObservationBatch, ObservationIdentity, StoredObservation,
    StoredScope,
};
use rusqlite::{Connection, Params, Statement, StatementStatus, params};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
#[path = "matched_roster_tests.rs"]
mod matched_roster_tests;

#[derive(Clone, Copy, Debug, Default)]
struct Work {
    fullscan: i32,
    sorts: i32,
    vm: i32,
}

const WORK_COUNTERS: [StatementStatus; 3] = [
    StatementStatus::FullscanStep,
    StatementStatus::Sort,
    StatementStatus::VmStep,
];

thread_local! {
    static ROSTER_WORK: Cell<(bool, Work, Work)> = Cell::new((false, Work::default(), Work::default()));
    static SCAN_WORK: Cell<Work> = Cell::new(Work::default());
    // Both benchmark arms exercise the same receipt/cursor and row admission.
    static LEGACY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn legacy_catalog() -> bool {
    LEGACY.get()
}

fn as_legacy<T>(operation: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            LEGACY.set(self.0);
        }
    }
    let _reset = Reset(LEGACY.replace(true));
    operation()
}

pub(super) fn reset_work() {
    ROSTER_WORK.set((false, Work::default(), Work::default()));
}

pub(super) fn reset_backfill_work() {
    SCAN_WORK.set(Work::default());
}

pub(super) fn clear_status(statement: &Statement<'_>) {
    for counter in WORK_COUNTERS {
        statement.reset_status(counter);
    }
}

fn work(statement: &Statement<'_>) -> Work {
    let [fullscan, sorts, vm] = WORK_COUNTERS.map(|counter| statement.get_status(counter));
    Work {
        fullscan,
        sorts,
        vm,
    }
}

pub(super) fn record_work(used_catalog: bool, list: &Statement<'_>, fact: &Statement<'_>) {
    ROSTER_WORK.set((used_catalog, work(list), work(fact)));
}

pub(super) fn record_backfill_work(statement: &Statement<'_>) {
    let previous = SCAN_WORK.get();
    let step = work(statement);
    SCAN_WORK.set(Work {
        fullscan: previous.fullscan + step.fullscan,
        sorts: previous.sorts + step.sorts,
        vm: previous.vm + step.vm,
    });
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenturm-session-catalog-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn db(&self) -> PathBuf {
        self.0.join("history.sqlite")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn version(connection: &Connection) -> i64 {
    connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap()
}

fn downgrade(connection: &Connection, version: i64) {
    connection
        .execute_batch("DROP TABLE IF EXISTS agenturm_request_index_state; DROP TABLE IF EXISTS agenturm_request_index;
                        DROP TABLE agenturm_session_catalog_state")
        .unwrap();
    if version < 29 {
        connection
            .execute_batch("DROP TABLE agenturm_session_summaries")
            .unwrap();
    }
    // Older versions never carried the sparse projection indexes.
    for name in crate::history_read::PROJECTION_INDEX_NAMES {
        connection
            .execute_batch(&format!("DROP INDEX IF EXISTS {name}"))
            .unwrap();
    }
    if version < 35 {
        connection
            .execute_batch(&format!(
                "DROP INDEX IF EXISTS {}",
                crate::history_read::SOURCE_GAP_INDEX_NAME
            ))
            .unwrap();
    }
    if version < 34 {
        connection
            .execute_batch(&format!(
                "DROP INDEX IF EXISTS {}",
                crate::history_read::WORKER_LIFECYCLE_INDEX_NAME
            ))
            .unwrap();
    }
    connection
        .execute(
            "UPDATE agenturm_store_meta SET value=?1 WHERE key='format'",
            [format!("agenturm.observation-store.v{version}")],
        )
        .unwrap();
    connection
        .pragma_update(None, "user_version", version)
        .unwrap();
}

fn event(id: &str, session: &str, time: u64) -> StoredObservation {
    StoredObservation {
        event_id: id.into(),
        revision: 0,
        observed_at_unix_ns: time,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn batch(
    source: &str,
    previous: Option<&str>,
    next: &str,
    events: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(source, previous.map(str::to_owned), next, events).unwrap()
}

// Metadata only. Prepare exactly `count` retained rows independently of
// summary maintenance, simulating a legacy history. Session names and times
// collide across sources; session 000 is much larger than the others.
fn seed(path: &Path, count: usize) {
    let mut store = Store::open(path).unwrap();
    let tx = store.connection.transaction().unwrap();
    for source in 0..4 {
        tx.execute(
            "INSERT INTO agenturm_ingest_receipts
             SELECT 'seed-' || ?1, 'harness.fixture' || ?1, 'synthetic', (?2+3-?1)/4",
            params![source, count],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO agenturm_history_batches(request_id, admitted_at_unix_ns)
             VALUES ('seed-' || ?1, 1)",
            [source],
        )
        .unwrap();
    }
    tx.execute(
        r#"WITH RECURSIVE numbers(n) AS (
             SELECT 0 UNION ALL SELECT n+1 FROM numbers WHERE n+1 < ?1
         ), sessions AS (
             SELECT n, CASE WHEN n < 768 OR n % 5 = 0 THEN (n/4) % 96 ELSE 0 END AS session
             FROM numbers
         )
         INSERT INTO agenturm_observations
            (source_id, event_id, revision, request_id, event_digest, scope,
             session_id, observed_at_unix_ns, kind_json)
         SELECT 'harness.fixture' || (n % 4), printf('event-%09d', n/4), 0,
                'seed-' || (n % 4), 'synthetic', 'session', printf('session-%03d', session),
                session * 100 + (n/4) % 10,
                CASE WHEN n < 384 THEN '{"kind":"lifecycle","state":"working","reason_code":null}'
                     WHEN n < 768 AND session % 2 = 0 THEN '{"kind":"relationship","relationship_kind":"delegated","parent_session_id":"parent"}'
                     ELSE '{"kind":"activity","category":"work"}' END
         FROM sessions"#,
        [count],
    ).unwrap();
    downgrade(&tx, 28);
    tx.commit().unwrap();
    checkpoint(&store);
}

fn checkpoint(store: &Store) {
    store
        .connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

fn finish_build(store: &mut Store, budget: usize) -> (usize, Duration) {
    let mut rows = 0;
    let mut longest = Duration::ZERO;
    loop {
        let start = Instant::now();
        let step = store.backfill_session_catalog(budget).unwrap();
        longest = longest.max(start.elapsed());
        rows += step.visited_observations;
        assert!(step.visited_observations <= budget);
        if step.ready {
            return (rows, longest);
        }
        assert!(step.visited_observations > 0);
    }
}

type Summaries = BTreeMap<(String, String), (u64, u64, u64)>;

fn summaries(store: &Store) -> Summaries {
    store.connection.prepare(
        "SELECT source_id, session_id, last_activity_unix_ns, observation_count, latest_sequence
         FROM agenturm_session_summaries",
    ).unwrap().query_map([], |row| Ok(((row.get(0)?, row.get(1)?), (row.get(2)?, row.get(3)?, row.get(4)?))))
        .unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn explain(reader: &Store, sql: &str, args: impl Params) -> String {
    reader
        .connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap()
        .query_map(args, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n")
}

fn append() -> ObservationBatch {
    batch(
        "harness.fixture1",
        None,
        "appended",
        vec![event("rerank", "session-000", 100_000)],
    )
}

fn check_append(writer: &mut Store, reader: &Store, print_work: bool) {
    let query = SessionQuery::latest(200);
    let first = reader.query_sessions(&query).unwrap();
    assert!(
        first
            .sessions
            .iter()
            .all(|row| row.session_id != "session-000")
    );
    let continuation = SessionQuery {
        snapshot_id: Some(first.snapshot_id),
        before: first.next_before.clone(),
        ..query.clone()
    };
    assert!(continuation.before.is_some());
    let expected_original = as_legacy(|| reader.query_sessions(&continuation)).unwrap();
    assert_eq!(
        reader.query_sessions(&continuation).unwrap(),
        expected_original
    );
    assert!(
        ROSTER_WORK.get().0,
        "a cursor at the head can use the summary index"
    );

    let mut expected = summaries(writer);
    let key = ("harness.fixture1".to_owned(), "session-000".to_owned());
    let old = expected[&key];
    assert_eq!(
        writer.commit_batch(&append()).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let refreshed = reader.query_sessions(&query).unwrap();
    let (indexed, list, facts) = ROSTER_WORK.get();
    assert!(
        indexed,
        "refresh did not execute the index path (including cache hits)"
    );
    assert_eq!(list.sorts + facts.sorts, 0, "{list:?} {facts:?}");
    assert!(
        list.fullscan <= 201 && facts.fullscan == 0,
        "{list:?} {facts:?}"
    );
    assert!(
        (1..10_000).contains(&list.vm) && (1..25_000).contains(&facts.vm),
        "{list:?} {facts:?}"
    );

    let top = &refreshed.sessions[0];
    let sequence = refreshed.snapshot_id.watermark();
    assert_eq!(
        (top.harness_id.as_str(), top.session_id.as_str()),
        (key.0.as_str(), key.1.as_str())
    );
    assert_eq!(
        (
            top.observed_at_unix_ns,
            top.review_version.receipt_sequence,
            top.review_version.retained_observations
        ),
        (100_000, sequence, old.1 + 1)
    );
    expected.insert(key, (100_000, old.1 + 1, sequence));
    assert_eq!(
        summaries(writer),
        expected,
        "only the appended key may change"
    );
    assert_eq!(
        writer.commit_batch(&append()).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(summaries(writer), expected);

    let order = explain(
        reader,
        &current_sql(false),
        params![
            sequence,
            None::<String>,
            None::<i64>,
            None::<String>,
            None::<String>,
            201,
            None::<String>
        ],
    );
    let cursor_plan = explain(
        reader,
        &current_sql(true),
        params![
            sequence,
            None::<String>,
            1000,
            "harness.fixture0",
            "session-010",
            201,
            None::<String>
        ],
    );
    let fact_plan = explain(
        reader,
        LATEST_FACT_SQL,
        params![
            "session-000",
            "harness.fixture1",
            sequence,
            "lifecycle",
            None::<i64>,
            None::<String>,
            None::<i64>,
            None::<i64>
        ],
    );
    assert!(
        order.contains(
            "SCAN agenturm_session_summaries USING INDEX agenturm_session_summaries_by_activity"
        ),
        "{order}"
    );
    assert!(
        cursor_plan.contains(
            "SEARCH agenturm_session_summaries USING INDEX agenturm_session_summaries_by_activity"
        ),
        "{cursor_plan}"
    );
    assert!(
        fact_plan.contains("SEARCH o USING INDEX agenturm_session_facts_by_kind"),
        "{fact_plan}"
    );
    assert!(fact_plan.contains("SEARCH h USING"), "{fact_plan}");
    for plan in [&order, &cursor_plan, &fact_plan] {
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }
    if print_work {
        eprintln!(
            "current roster work: list={list:?} facts={facts:?}\n{order}\n{cursor_plan}\n{fact_plan}"
        );
    }

    assert_eq!(
        as_legacy(|| reader.query_sessions(&query)).unwrap(),
        refreshed
    );
    // A source-restricted page must fill after filtering, and its cursor must
    // lead to the same next page with either implementation.
    let sources = BTreeSet::from([ExtensionId::parse("harness.fixture2").unwrap()]);
    let scoped = SessionQuery::latest(50);
    let restricted = reader
        .query_sessions_from_sources(&scoped, &sources)
        .unwrap();
    assert_eq!(restricted.sessions.len(), 50);
    assert_eq!(
        as_legacy(|| reader.query_sessions_from_sources(&scoped, &sources)).unwrap(),
        restricted
    );
    let scoped_cursor = SessionQuery {
        snapshot_id: Some(restricted.snapshot_id),
        before: restricted.next_before,
        ..scoped
    };
    assert_eq!(
        reader
            .query_sessions_from_sources(&scoped_cursor, &sources)
            .unwrap(),
        as_legacy(|| reader.query_sessions_from_sources(&scoped_cursor, &sources)).unwrap()
    );
    let single = SessionQuery {
        harness_id: Some("harness.fixture3".into()),
        ..SessionQuery::latest(50)
    };
    assert_eq!(
        reader.query_sessions(&single).unwrap(),
        as_legacy(|| reader.query_sessions(&single)).unwrap()
    );

    assert_eq!(
        reader.query_sessions(&continuation).unwrap(),
        expected_original
    );
    assert!(
        !ROSTER_WORK.get().0,
        "cursor after append must use historical aggregates"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn post_append_catalog_matches_aggregate_with_bounded_work() {
    let fixture = Fixture::new();
    seed(&fixture.db(), 24_000);
    let reader = Store::open_read_only(fixture.db()).unwrap();
    let archive = reader.query_sessions(&SessionQuery::latest(200)).unwrap();
    assert_eq!(version(&reader.connection), 28);
    assert_eq!(archive.sessions.len(), 200);
    let recent_archive = reader
        .recent_sessions_during_catalog_build()
        .unwrap()
        .unwrap();
    assert!(!recent_archive.sessions.is_empty() && recent_archive.sessions.len() <= 16);
    assert_eq!(recent_archive.snapshot_id, archive.snapshot_id);
    assert!(recent_archive.next_before.is_none());
    assert!(recent_archive.lifecycle_coverage_partial);
    for row in &recent_archive.sessions {
        assert!(
            archive
                .sessions
                .iter()
                .any(|full| full.harness_id == row.harness_id
                    && full.session_id == row.session_id
                    && full.review_version == row.review_version),
            "recent rows must include their full retained version"
        );
    }
    let mut writer = Store::open(fixture.db()).unwrap();
    assert!(!backfill::is_ready(&writer.connection).unwrap());
    assert!(
        summaries(&writer).is_empty(),
        "open must not scan and populate summaries"
    );
    assert_eq!(
        reader.query_sessions(&SessionQuery::latest(200)).unwrap(),
        archive
    );
    assert!(!ROSTER_WORK.get().0);
    let recent_upgraded = reader
        .recent_sessions_during_catalog_build()
        .unwrap()
        .unwrap();
    assert!(!recent_upgraded.lifecycle_coverage_partial);
    assert!(
        recent_upgraded
            .sessions
            .iter()
            .all(|row| archive.sessions.contains(row))
    );
    assert_eq!(finish_build(&mut writer, 137).0, 24_000);
    assert_eq!(reader.recent_sessions_during_catalog_build().unwrap(), None);
    assert_eq!(
        reader.query_sessions(&SessionQuery::latest(200)).unwrap(),
        archive
    );
    assert!(
        ROSTER_WORK.get().0,
        "readiness must supersede the fallback cache"
    );
    check_append(&mut writer, &reader, false);
}

#[cfg(target_os = "linux")]
#[test]
fn upgrades_archives_resumes_after_restart_and_restores_a_partial_catalog() {
    let fixture = Fixture::new();
    let backup = fixture.0.join("restored.sqlite");
    let mut writer = Store::open(fixture.db()).unwrap();
    let source = "harness.fixture";
    writer
        .commit_batch(&batch(
            source,
            None,
            "initial",
            vec![
                event("a-low", "a", 10),
                event("a-high", "a", 100),
                event("b", "b", 20),
                event("z", "z", 200),
            ],
        ))
        .unwrap();
    downgrade(&writer.connection, 29);
    writer
        .connection
        .execute(
            "UPDATE agenturm_session_summaries SET observation_count=99",
            [],
        )
        .unwrap();
    drop(writer);
    let mut reader = Store::open_read_only(fixture.db()).unwrap();
    let query = SessionQuery::latest(2);
    let old = reader.query_sessions(&query).unwrap();
    assert_eq!(old.sessions[0].review_version.retained_observations, 1);
    assert_eq!(version(&reader.connection), 29);
    assert!(reader.backfill_session_catalog(1).is_err());
    let mut writer = Store::open(fixture.db()).unwrap();
    assert_eq!(reader.query_sessions(&query).unwrap(), old);
    assert!(matches!(
        writer.backfill_session_catalog(0),
        Err(StoreError::Invalid(_))
    ));
    writer
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER abort_progress BEFORE UPDATE ON agenturm_session_catalog_state
         BEGIN SELECT raise(ABORT, 'interrupted step'); END;",
        )
        .unwrap();
    assert!(writer.backfill_session_catalog(1).is_err());
    assert!(
        summaries(&writer).is_empty(),
        "a failed step cannot publish its deltas"
    );
    writer
        .connection
        .execute_batch("DROP TRIGGER abort_progress")
        .unwrap();
    assert_eq!(
        writer.backfill_session_catalog(1).unwrap(),
        SessionCatalogBackfill {
            visited_observations: 1,
            ready: false
        }
    );
    assert_eq!(summaries(&writer).len(), 1);
    drop(writer);

    let mut writer = Store::open(fixture.db()).unwrap();
    writer
        .commit_batch(&batch(
            source,
            Some("initial"),
            "live",
            vec![
                event("a-late", "a", 75),
                event("new-before", "0-new", 150),
                event("new-after", "zz-new", 175),
            ],
        ))
        .unwrap();
    // Removes a covered legacy row and an unvisited legacy row, but leaves
    // another legacy row and a live row in the same partially covered key.
    assert_eq!(
        writer
            .prune_observations_before(50)
            .unwrap()
            .removed_observations,
        2
    );
    assert!(!backfill::is_ready(&writer.connection).unwrap());
    let current = reader.query_sessions(&SessionQuery::latest(20)).unwrap();
    assert_eq!(
        current
            .sessions
            .iter()
            .find(|r| r.session_id == "a")
            .unwrap()
            .review_version
            .retained_observations,
        2
    );
    reader.backup_to(&backup).unwrap();
    let backup_reader = Store::open_read_only(&backup).unwrap();
    let fallback = backup_reader
        .query_sessions(&SessionQuery::latest(20))
        .unwrap();
    assert_eq!(fallback.sessions.len(), current.sessions.len());
    assert!(!ROSTER_WORK.get().0);
    let mut restored = Store::open_collector(&backup).unwrap();
    assert!(!backfill::is_ready(&restored.connection).unwrap());
    assert_eq!(summaries(&restored), summaries(&writer));
    assert_eq!(finish_build(&mut restored, 1).0, 3);
    assert_eq!(finish_build(&mut writer, 2).0, 4); // includes one visit past the fixed end
    assert_eq!(summaries(&restored), summaries(&writer));
    assert_eq!(
        backup_reader
            .query_sessions(&SessionQuery::latest(20))
            .unwrap(),
        fallback
    );
    assert!(ROSTER_WORK.get().0);
    assert_eq!(
        reader.query_sessions(&SessionQuery::latest(20)).unwrap(),
        current
    );
    assert_eq!(
        restored
            .backfill_session_catalog(1)
            .unwrap()
            .visited_observations,
        0
    );
}

#[cfg(target_os = "linux")]
#[test]
fn corrections_and_pruning_use_retained_rows_and_only_affected_keys() {
    let fixture = Fixture::new();
    let mut store = Store::open(fixture.db()).unwrap();
    let mut discovery = event("discovery", "a", 0);
    discovery.kind = ObservationKind::Activity {
        category: "session_discovered".into(),
    };
    let mut source_row = event("source", "unused", 450);
    source_row.identity.session_id = None;
    source_row.identity.scope = StoredScope::Source;
    source_row.kind = ObservationKind::Diagnostic {
        code: "possible_source_gap".into(),
        severity: "warning".into(),
    };
    let source = "harness.fixture";
    let initial = batch(
        source,
        None,
        "first",
        vec![
            discovery,
            event("moved", "a", 90),
            event("only", "b", 20),
            event("unrelated", "c", 300),
            source_row,
        ],
    );
    store.commit_batch(&initial).unwrap();
    let mut revision = event("moved", "b", 15);
    revision.revision = 1;
    let correction = batch(source, Some("first"), "second", vec![revision]);
    store.commit_batch(&correction).unwrap();
    let with_correction = summaries(&store);
    assert_eq!(with_correction.len(), 3);
    assert_eq!(with_correction[&(source.into(), "a".into())], (90, 2, 1));
    assert_eq!(with_correction[&(source.into(), "b".into())], (20, 2, 2));
    store
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER keep_other_session BEFORE UPDATE ON agenturm_session_summaries
         WHEN OLD.session_id='c' BEGIN SELECT raise(ABORT, 'rewrote unrelated summary'); END;
         CREATE TEMP TRIGGER keep_other_session_delete BEFORE DELETE ON agenturm_session_summaries
         WHEN OLD.session_id='c' BEGIN SELECT raise(ABORT, 'deleted unrelated summary'); END;
         CREATE TEMP TRIGGER fail_checkpoint BEFORE UPDATE ON agenturm_source_state
         WHEN NEW.cursor='fail' BEGIN SELECT raise(ABORT, 'commit failure'); END;",
        )
        .unwrap();
    assert!(
        store
            .commit_batch(&batch(
                source,
                Some("second"),
                "fail",
                vec![event("failure", "a", 600)]
            ))
            .is_err()
    );
    assert_eq!(summaries(&store), with_correction);
    assert_eq!(
        store
            .prune_observations_before(100)
            .unwrap()
            .removed_observations,
        3
    );
    let pruned = summaries(&store);
    assert_eq!(pruned[&(source.into(), "a".into())], (0, 1, 1)); // maximum timestamp removed
    assert!(!pruned.contains_key(&(source.into(), "b".into()))); // last row removed
    assert_eq!(
        pruned[&(source.into(), "c".into())],
        with_correction[&(source.into(), "c".into())]
    );
    assert_eq!(
        store.commit_batch(&correction).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(
        store
            .commit_batch(&batch(
                source,
                Some("second"),
                "third",
                vec![event("too-old", "d", 2)]
            ))
            .unwrap(),
        CommitOutcome::Committed { inserted: 0 }
    );
    assert_eq!(summaries(&store), pruned);
    assert_eq!(
        store.query_sessions(&SessionQuery::latest(10)).unwrap(),
        as_legacy(|| store.query_sessions(&SessionQuery::latest(10))).unwrap()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn writer_steps_stay_bounded_inside_wide_ties_and_allow_concurrent_admissions() {
    let fixture = Fixture::new();
    let writer = Store::open(fixture.db()).unwrap();
    writer.connection.execute_batch(
        "INSERT INTO agenturm_ingest_receipts VALUES ('fixture','harness.fixture','synthetic',6000);
         INSERT INTO agenturm_history_batches(request_id) VALUES ('fixture');
         WITH RECURSIVE number(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM number WHERE n < 6000)
         INSERT INTO agenturm_observations
            (source_id, event_id, revision, request_id, event_digest, scope, session_id, observed_at_unix_ns, kind_json)
         SELECT 'harness.fixture' || n, 'event', 0, 'fixture', 'synthetic', 'session', 'shared', 100,
                '{\"kind\":\"activity\",\"category\":\"work\"}'
         FROM number;",
    ).unwrap();
    downgrade(&writer.connection, 28);
    drop(writer);
    let mut writer = Store::open_collector(fixture.db()).unwrap();
    let reader = Store::open_read_only(fixture.db()).unwrap();
    assert_eq!(
        writer
            .backfill_session_catalog(37)
            .unwrap()
            .visited_observations,
        37
    );
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let sync = &barrier;
        let disk = fixture.db();
        let admissions = scope.spawn(move || {
            let mut producer = Store::open_collector(disk).unwrap();
            let mut cursor = None;
            sync.wait();
            for i in 0..20 {
                let next = i.to_string();
                producer
                    .commit_batch(&batch(
                        "harness.fixture1",
                        cursor.as_deref(),
                        &next,
                        vec![event(&next, "shared", 90 + i)],
                    ))
                    .unwrap();
                cursor = Some(next);
                std::thread::yield_now();
            }
        });
        barrier.wait();
        let mut visited = 37;
        loop {
            let step = writer.backfill_session_catalog(37).unwrap();
            let work = SCAN_WORK.get();
            assert_eq!(work.sorts, 0, "{work:?}");
            assert!(work.fullscan <= 37 && work.vm < 1800, "{work:?}");
            visited += step.visited_observations;
            if step.ready {
                break;
            }
            std::thread::yield_now();
        }
        assert!((6000..=6021).contains(&visited));
        admissions.join().unwrap();
    });
    let state = summaries(&writer);
    assert_eq!(state.len(), 6000);
    assert_eq!(
        state[&("harness.fixture1".into(), "shared".into())],
        (109, 21, 21)
    );
    let query = SessionQuery::latest(200);
    assert_eq!(
        reader.query_sessions(&query).unwrap(),
        as_legacy(|| reader.query_sessions(&query)).unwrap()
    );
}

// The end-to-end PTY benchmark uses the same skewed fixture as the storage
// benchmark below. Setup and migrations are never part of the timed interval.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "prepare a fresh synthetic HOME for the release PTY benchmark"]
fn seed_reference_cockpit_history() {
    let home = std::fs::canonicalize(std::env::var_os("AGENTURM_REFERENCE_HOME").unwrap()).unwrap();
    let temporary = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    assert!(home != temporary && home.starts_with(&temporary));
    assert!(
        home.read_dir().unwrap().next().is_none(),
        "fixture HOME must be empty"
    );
    let state = home.join(".local/state/agenturm-rust");
    std::fs::create_dir_all(&state).unwrap();
    let path = state.join("history.sqlite");
    seed(&path, 1_000_000);
    let mut store = Store::open_collector(&path).unwrap();
    assert_eq!(finish_build(&mut store, 4096).0, 1_000_000);
    let mut scanned = 0;
    loop {
        let step = store.backfill_request_index(4096).unwrap();
        scanned += step.scanned;
        if step.ready {
            break;
        }
        assert!(step.scanned > 0);
    }
    assert_eq!(scanned, 1_000_000);
    checkpoint(&store);
    std::fs::write(home.join("agenturm-reference-fixture-v1"), b"1000000\n").unwrap();
}

fn remove_sqlite_trial(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let lock = path.parent().unwrap().join(format!(
        ".{}.agenturm-writer.lock",
        path.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_file(lock);
}

fn compact_append(cursor: &str) -> ObservationBatch {
    batch(
        "harness.fixture3",
        Some(cursor),
        "compact-appended",
        vec![event("rerank-compact", "session-000", 100_000)],
    )
}

// Seeds the schema-36 compact candidate with the same million-observation
// scale as the legacy fixture, using deterministic batches of at most
// MAX_BATCH_EVENTS observations. Returns the last cursor for the source used
// by the timed append.
fn for_each_roster_seed_batch(
    count: usize,
    mut admit: impl FnMut(&ObservationBatch, usize),
) -> String {
    assert!(count >= 4 && count.is_multiple_of(4));
    let per_source = count / 4;
    let mut last_cursor = String::new();
    for source in 0..4 {
        let source_id = format!("harness.fixture{source}");
        let mut previous: Option<String> = None;
        let mut offset = 0;
        while offset < per_source {
            let end = (offset + 2048).min(per_source);
            let mut observations = Vec::with_capacity(end - offset);
            for n in offset..end {
                let session = (n + source) % 200;
                observations.push(event(
                    &format!("event-{n:09}"),
                    &format!("session-{session:03}"),
                    (session * 100 + n % 10) as u64,
                ));
            }
            let next = format!("cursor-{source}-{end}");
            let batch = ObservationBatch::new_deterministic(
                &source_id,
                previous.clone(),
                &next,
                observations,
            )
            .unwrap();
            admit(&batch, end - offset);
            previous = Some(next.clone());
            if source == 3 {
                last_cursor = next;
            }
            offset = end;
        }
    }
    last_cursor
}

fn seed_compact(path: &Path, count: usize) -> String {
    let mut store = CompactStore::create_fresh(path).unwrap();
    let last_cursor = for_each_roster_seed_batch(count, |batch, inserted| {
        assert_eq!(store.admit_batch(batch).unwrap().inserted(), inserted);
    });
    store
        .diagnostic_connection()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(store);
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    last_cursor
}

// cargo test --release -p agenturm-store benchmark_million_observation_roster -- --ignored --nocapture
#[cfg(target_os = "linux")]
#[test]
#[ignore = "release-only benchmark for the million-observation acceptance workload"]
fn benchmark_million_observation_roster() {
    let fixture = Fixture::new();
    let baseline = fixture.db();
    let indexed = fixture.0.join("indexed.sqlite");
    let trial = fixture.0.join("trial.sqlite");
    seed(&baseline, 1_000_000);
    std::fs::copy(&baseline, &indexed).unwrap();
    let setup = Instant::now();
    let mut writer = Store::open(&indexed).unwrap();
    let migration = setup.elapsed();
    let start = Instant::now();
    let (visited, longest) = finish_build(&mut writer, 4096);
    let backfill = start.elapsed();
    assert_eq!(visited, 1_000_000);
    checkpoint(&writer);
    drop(writer);
    let growth =
        std::fs::metadata(&indexed).unwrap().len() - std::fs::metadata(&baseline).unwrap().len();
    eprintln!(
        "schema_ms={:.3} backfill_ms={:.3} longest_writer_step_ms={:.3} checkpointed_growth_bytes={growth}",
        ms(migration),
        ms(backfill),
        ms(longest)
    );

    // Use another copy for comparison: no aggregate query is inside the timed
    // intervals, and all repetitions begin with the same source cursor/head.
    std::fs::copy(&indexed, &trial).unwrap();
    let mut writer = Store::open(&trial).unwrap();
    let reader = Store::open_read_only(&trial).unwrap();
    check_append(&mut writer, &reader, true);
    drop(reader);
    checkpoint(&writer);
    drop(writer);
    std::fs::remove_file(&trial).unwrap();

    let compact_base = fixture.0.join("compact-base.sqlite");
    let compact_trial = fixture.0.join("compact-trial.sqlite");
    let hybrid_trial = fixture.0.join("hybrid-trial.sqlite");
    let compact_seed_start = Instant::now();
    let compact_cursor = seed_compact(&compact_base, 1_000_000);
    eprintln!("compact_seed_ms={:.3}", ms(compact_seed_start.elapsed()));

    let repeats = std::env::var("AGENTURM_CATALOG_BENCH_REPEATS")
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(12);
    assert!(repeats >= 2);
    let mut result = [
        (Vec::new(), Vec::new()),
        (Vec::new(), Vec::new()),
        (Vec::new(), Vec::new()),
        (Vec::new(), Vec::new()),
    ];
    let query = SessionQuery::latest(200);
    let event = append();
    let compact_event = compact_append(&compact_cursor);
    let mut diagnostics = serde_json::Map::new();
    for round in 0..repeats {
        let order = match round % 4 {
            0 => [0, 1, 2, 3],
            1 => [1, 2, 3, 0],
            2 => [2, 3, 0, 1],
            _ => [3, 0, 1, 2],
        };
        for arm in order {
            if arm == 2 || arm == 3 {
                let trial = if arm == 2 {
                    &compact_trial
                } else {
                    &hybrid_trial
                };
                let arm_name = if arm == 2 { "compact" } else { "hybrid" };
                remove_sqlite_trial(trial);
                std::fs::copy(&compact_base, trial).unwrap();
                let mut writer = CompactStore::open_existing(trial).unwrap();
                if arm == 3 {
                    writer.configure_hybrid_session_index_for_test().unwrap();
                }
                let _hybrid_guard = if arm == 3 {
                    Some(crate::v2_history::use_hybrid_session_index_for_test())
                } else {
                    None
                };
                writer
                    .diagnostic_connection()
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                    .unwrap();
                assert_eq!(writer.query_sessions(&query).unwrap().sessions.len(), 200);
                let start = Instant::now();
                let outcome = writer.admit_batch(&compact_event).unwrap();
                let commit = start.elapsed();
                let start = Instant::now();
                let page = writer.query_sessions(&query).unwrap();
                let refresh = start.elapsed();
                assert_eq!(outcome.inserted(), 1);
                assert_eq!(page.sessions[0].observed_at_unix_ns, 100_000);
                result[arm].0.push(ms(commit));
                result[arm].1.push(ms(refresh));
                if round == 0 {
                    let guard = crate::v2_roster::roster_work::trace_guard();
                    let trace_start = Instant::now();
                    let traced = writer.query_sessions(&query).unwrap();
                    let trace_elapsed = trace_start.elapsed();
                    let work = crate::v2_roster::roster_work::snapshot();
                    drop(guard);
                    assert_eq!(traced.sessions.len(), 200);
                    diagnostics.insert(
                        arm_name.to_owned(),
                        serde_json::json!({
                            "elapsed_ms": ms(trace_elapsed),
                            "roster_rows": traced.sessions.len(),
                            "work": work.to_json(),
                        }),
                    );
                }
                writer
                    .diagnostic_connection()
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                    .unwrap();
                drop(writer);
                remove_sqlite_trial(trial);
                continue;
            }
            std::fs::copy(if arm == 0 { &baseline } else { &indexed }, &trial).unwrap();
            let mut writer = Store::open(&trial).unwrap();
            if arm == 0 {
                downgrade(&writer.connection, 28);
            }
            checkpoint(&writer);
            let reader = Store::open_read_only(&trial).unwrap();
            // Same warm-up: one initial 200-row page on the same connection.
            assert_eq!(reader.query_sessions(&query).unwrap().sessions.len(), 200);
            let start = Instant::now();
            let outcome = if arm == 0 {
                as_legacy(|| writer.commit_batch(&event))
            } else {
                writer.commit_batch(&event)
            };
            let commit = start.elapsed();
            let start = Instant::now();
            let page = reader.query_sessions(&query).unwrap();
            let refresh = start.elapsed();
            assert_eq!(outcome.unwrap(), CommitOutcome::Committed { inserted: 1 });
            assert_eq!(page.sessions[0].observed_at_unix_ns, 100_000);
            result[arm].0.push(ms(commit));
            result[arm].1.push(ms(refresh));
            if round == 0 && arm == 1 {
                let allowed_sources = (0..4)
                    .map(|source| ExtensionId::parse(format!("harness.fixture{source}")).unwrap())
                    .collect();
                let trace_start = Instant::now();
                let traced = reader
                    .query_sessions_from_sources(&query, &allowed_sources)
                    .unwrap();
                let trace_elapsed = trace_start.elapsed();
                let (used_catalog, list, fact) = ROSTER_WORK.get();
                assert_eq!(traced.sessions.len(), 200);
                diagnostics.insert(
                    "indexed".to_owned(),
                    serde_json::json!({
                        "elapsed_ms": ms(trace_elapsed),
                        "roster_rows": traced.sessions.len(),
                        "legacy_work": {
                            "used_catalog": used_catalog,
                            "list": {
                                "fullscan": list.fullscan,
                                "sorts": list.sorts,
                                "vm": list.vm,
                            },
                            "fact": {
                                "fullscan": fact.fullscan,
                                "sorts": fact.sorts,
                                "vm": fact.vm,
                            },
                        },
                    }),
                );
            }
            // Close the reader first so a writable connection can remove the
            // WAL before this filename is reused for the next seeded copy.
            drop(reader);
            checkpoint(&writer);
            drop(writer);
            std::fs::remove_file(&trial).unwrap();
        }
    }
    eprintln!(
        "C10_BENCH_SAMPLES {}",
        serde_json::json!({
            "repeats": repeats,
            "arms": {
                "aggregate": {"commit_ms": result[0].0, "roster_refresh_ms": result[0].1},
                "indexed": {"commit_ms": result[1].0, "roster_refresh_ms": result[1].1},
                "compact": {"commit_ms": result[2].0, "roster_refresh_ms": result[2].1},
                "hybrid": {"commit_ms": result[3].0, "roster_refresh_ms": result[3].1},
            },
            "diagnostics": diagnostics,
        })
    );
    for (arm, (commits, refreshes)) in result.iter_mut().enumerate() {
        commits.sort_by(f64::total_cmp);
        refreshes.sort_by(f64::total_cmp);
        let p95 = (repeats * 95).div_ceil(100) - 1;
        eprintln!(
            "arm={} repeats={repeats} commit_p50_ms={:.4} commit_p95_ms={:.4} refresh_p50_ms={:.4} refresh_p95_ms={:.4}",
            ["aggregate", "indexed", "compact", "hybrid"][arm],
            median(commits),
            commits[p95],
            median(refreshes),
            refreshes[p95]
        );
    }
    let prior = median(&result[0].0);
    let added = median(&result[1].0) - prior;
    eprintln!(
        "added_commit_p50_ms={added:.4} added_commit_p50_percent={:.2}",
        100.0 * added / prior
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "test-only diagnostic benchmark for batched roster lifecycle lookup"]
fn benchmark_batched_max_sequence_roster() {
    let fixture = Fixture::new();
    let compact_base = fixture.0.join("compact-base.sqlite");
    let compact_trial = fixture.0.join("compact-trial.sqlite");
    let batched_trial = fixture.0.join("batched-trial.sqlite");
    let seed_start = Instant::now();
    let compact_cursor = seed_compact(&compact_base, 1_000_000);
    eprintln!("compact_seed_ms={:.3}", ms(seed_start.elapsed()));

    let repeats = std::env::var("AGENTURM_ROSTER_BATCH_REPEATS")
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(4);
    assert!((2..=12).contains(&repeats));
    let query = SessionQuery::latest(200);
    let event = compact_append(&compact_cursor);
    let mut result = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
    let mut diagnostics = serde_json::Map::new();

    for round in 0..repeats {
        let order = if round % 2 == 0 { [0, 1] } else { [1, 0] };
        for arm in order {
            let trial = if arm == 0 {
                &compact_trial
            } else {
                &batched_trial
            };
            let arm_name = if arm == 0 {
                "compact"
            } else {
                "compact_batched_max_sequence"
            };
            remove_sqlite_trial(trial);
            std::fs::copy(&compact_base, trial).unwrap();
            let mut writer = CompactStore::open_existing(trial).unwrap();
            let warm = if arm == 0 {
                writer.query_sessions(&query).unwrap()
            } else {
                crate::v2_roster::query_sessions_batched_max_sequence_for_test(
                    writer.diagnostic_connection(),
                    &query,
                )
                .unwrap()
            };
            assert_eq!(warm.sessions.len(), 200);

            let start = Instant::now();
            let outcome = writer.admit_batch(&event).unwrap();
            let commit = start.elapsed();
            let start = Instant::now();
            let page = if arm == 0 {
                writer.query_sessions(&query).unwrap()
            } else {
                crate::v2_roster::query_sessions_batched_max_sequence_for_test(
                    writer.diagnostic_connection(),
                    &query,
                )
                .unwrap()
            };
            let refresh = start.elapsed();
            assert_eq!(outcome.inserted(), 1);
            assert_eq!(page.sessions[0].observed_at_unix_ns, 100_000);
            if arm == 1 {
                assert_eq!(page, writer.query_sessions(&query).unwrap());
            }
            result[arm].0.push(ms(commit));
            result[arm].1.push(ms(refresh));

            if round == 0 {
                let guard = crate::v2_roster::roster_work::trace_guard();
                let trace_start = Instant::now();
                let traced = if arm == 0 {
                    writer.query_sessions(&query).unwrap()
                } else {
                    crate::v2_roster::query_sessions_batched_max_sequence_for_test(
                        writer.diagnostic_connection(),
                        &query,
                    )
                    .unwrap()
                };
                let trace_elapsed = trace_start.elapsed();
                let work = crate::v2_roster::roster_work::snapshot().to_json();
                drop(guard);
                assert_eq!(traced.sessions.len(), 200);
                let max_sequence_calls = work["points"]["max_sequence"]["calls"].as_u64().unwrap();
                assert_eq!(max_sequence_calls, if arm == 0 { 200 } else { 1 });
                assert_eq!(
                    work["total_queries"].as_u64(),
                    Some(if arm == 0 { 805 } else { 606 }),
                    "only max-sequence round trips are batched"
                );
                diagnostics.insert(
                    arm_name.to_owned(),
                    serde_json::json!({
                        "elapsed_ms": ms(trace_elapsed),
                        "roster_rows": traced.sessions.len(),
                        "work": work,
                    }),
                );
            }
            drop(writer);
            remove_sqlite_trial(trial);
        }
    }

    for (arm, (commits, refreshes)) in result.iter_mut().enumerate() {
        commits.sort_by(f64::total_cmp);
        refreshes.sort_by(f64::total_cmp);
        let p95 = (repeats * 95).div_ceil(100) - 1;
        eprintln!(
            "arm={} repeats={repeats} commit_p50_ms={:.4} commit_p95_ms={:.4} refresh_p50_ms={:.4} refresh_p95_ms={:.4}",
            ["compact", "compact_batched_max_sequence"][arm],
            median(commits),
            commits[p95],
            median(refreshes),
            refreshes[p95]
        );
    }
    let compact_p95 = result[0].1[(repeats * 95).div_ceil(100) - 1];
    let batched_p95 = result[1].1[(repeats * 95).div_ceil(100) - 1];
    eprintln!(
        "C10_ROSTER_BATCHED_MAX_SEQUENCE_DIAGNOSTIC {}",
        serde_json::json!({
            "repeats": repeats,
            "arms": {
                "compact": {"commit_ms": result[0].0, "roster_refresh_ms": result[0].1},
                "compact_batched_max_sequence": {"commit_ms": result[1].0, "roster_refresh_ms": result[1].1},
            },
            "diagnostics": diagnostics,
            "refresh_p95_delta_ms": batched_p95 - compact_p95,
            "qualified": false,
            "diagnostic_only": true,
        })
    );
}

#[test]
fn roster_batched_max_sequence_matches_default_across_sources_and_corrections() {
    let fixture = Fixture::new();
    let path = fixture.0.join("compact.sqlite");
    let mut store = CompactStore::create_fresh(&path).unwrap();
    for source in 0..4 {
        let source_id = format!("harness.fixture{source}");
        let mut initial = Vec::new();
        for session in 0..12 {
            let session_id = format!("session-{session:02}");
            let mut lifecycle = event(
                &format!("lifecycle-{session:02}"),
                &session_id,
                100 + session as u64,
            );
            lifecycle.identity.turn_id = Some("main".into());
            lifecycle.kind = ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            };
            initial.push(lifecycle);
            initial.push(event(
                &format!("activity-{session:02}"),
                &session_id,
                150 + session as u64,
            ));
        }
        let mut gap = event("source-gap", "unused", 1);
        gap.identity.scope = StoredScope::Source;
        gap.identity.session_id = None;
        gap.kind = ObservationKind::Diagnostic {
            code: "possible_source_gap".into(),
            severity: "warning".into(),
        };
        initial.push(gap);
        store
            .admit_batch(&batch(&source_id, None, "seed", initial))
            .unwrap();

        let mut correction = event("lifecycle-05", "session-05", 205);
        correction.revision = 1;
        correction.identity.turn_id = Some("main".into());
        correction.kind = ObservationKind::Lifecycle {
            state: "failed".into(),
            reason_code: Some("corrected".into()),
        };
        store
            .admit_batch(&batch(
                &source_id,
                Some("seed"),
                "corrected",
                vec![correction],
            ))
            .unwrap();
    }

    let query = SessionQuery::latest(40);
    let expected = store.query_sessions(&query).unwrap();
    let guard = crate::v2_roster::roster_work::trace_guard();
    let actual = crate::v2_roster::query_sessions_batched_max_sequence_for_test(
        store.diagnostic_connection(),
        &query,
    )
    .unwrap();
    let work = crate::v2_roster::roster_work::snapshot().to_json();
    drop(guard);

    assert_eq!(actual, expected);
    assert_eq!(
        work["points"]["max_sequence"]["calls"].as_u64(),
        Some(1),
        "the bounded page uses one grouped maximum-sequence query"
    );
    assert!(actual.sessions.iter().any(|session| {
        session
            .lifecycle
            .as_ref()
            .is_some_and(|lifecycle| lifecycle.state == "failed")
    }));

    let mut pinned = query;
    pinned.snapshot_id = Some(expected.snapshot_id);
    assert!(matches!(
        crate::v2_roster::query_sessions_batched_max_sequence_for_test(
            store.diagnostic_connection(),
            &pinned,
        ),
        Err(StoreError::Invalid(
            "batched max-sequence test query requires an unpinned current page"
        ))
    ));
}

#[test]
fn catalog_first_page_load_stays_bounded_on_telemetry_heavy_history() {
    // Regression guard for the 0.3.26/0.3.27 roster stall: per-session
    // lifecycle fact queries carried a correlated newer-turn scan over
    // the whole source, making the first (uncached) roster page cost
    // ~7s on this fixture (0.3.25: ~10ms). The bound below is generous
    // for debug CI while still catching that order-of-magnitude blowup.
    let dir = std::env::temp_dir().join(format!("agenturm-catalog-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.sqlite");
    {
        let mut store = Store::open(&path).unwrap();
        let tx = store.connection.transaction().unwrap();
        for source in 0..4 {
            tx.execute(
                "INSERT INTO agenturm_ingest_receipts SELECT 'seed-'||?1,'harness.fixture'||?1,'synthetic',1",
                [source],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO agenturm_history_batches(request_id, admitted_at_unix_ns) VALUES ('seed-'||?1,1)",
                [source],
            )
            .unwrap();
        }
        // Per session (148 rows): 100 usage, 28 lifecycle turns, one
        // corrected lifecycle event, 9 later failed lifecycles, 8 worker
        // lifecycles, 2 tool rows.
        tx.execute_batch(
            r#"WITH RECURSIVE numbers(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM numbers WHERE n+1 < 200*148),
               classified AS (
                 SELECT n,
                   n % 4 AS source,
                   (n / 4) / 148 % 50 AS session,
                   ((n / 4) % 148) AS slot
                 FROM numbers
               )
               INSERT INTO agenturm_observations
                 (source_id, event_id, revision, request_id, event_digest, scope,
                  session_id, worker_id, turn_id, observed_at_unix_ns, kind_json)
               SELECT 'harness.fixture'||source,
                      CASE WHEN slot=0 OR slot=128 THEN 's'||session||'-corr-target'
                           WHEN slot=1 THEN 's'||session||'-life-end'
                           ELSE 's'||session||'-event-'||slot END,
                      CASE WHEN slot=128 THEN 1 ELSE 0 END,
                      'seed-'||source, 'synthetic', 'session',
                      'session-'||session,
                      CASE WHEN slot>=138 THEN 'worker-'||(slot-138) END,
                      CASE WHEN slot>=100 AND slot<128 THEN 'turn-'||(slot-100)
                           ELSE 'turn-main' END,
                      1700000000000 + n*1000,
                      CASE
                        WHEN slot<100 THEN '{"kind":"usage","input_tokens":10,"output_tokens":5,"cache_read_tokens":null,"cache_write_tokens":null,"total_tokens":15}'
                        WHEN slot<128 THEN '{"kind":"lifecycle","state":"completed","reason_code":null}'
                        WHEN slot<138 THEN '{"kind":"lifecycle","state":"failed","reason_code":"boom"}'
                        WHEN slot<146 THEN '{"kind":"lifecycle","state":"completed","reason_code":null}'
                        ELSE '{"kind":"tool","category":"shell","result":"succeeded"}'
                      END
               FROM classified"#,
        )
        .unwrap();
        downgrade(&tx, 28);
        tx.commit().unwrap();
        checkpoint(&store);
    }
    {
        let mut store = Store::open(&path).unwrap();
        finish_build(&mut store, 4096);
        checkpoint(&store);
    }
    let reader = Store::open_read_only(&path).unwrap();
    let start = Instant::now();
    let page = reader.query_sessions(&SessionQuery::latest(200)).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(page.sessions.len(), 200);
    assert!(
        elapsed < Duration::from_secs(2),
        "first roster page took {elapsed:?} on a 200-session telemetry-heavy store"
    );
    // Correction semantics survive the fast path: the latest main-agent
    // lifecycle facts for these sessions are the failed corrections.
    assert!(
        page.sessions.iter().any(|session| session
            .lifecycle
            .as_ref()
            .is_some_and(|lifecycle| lifecycle.state == "failed")),
        "expected a corrected failed lifecycle on the first page"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn roster_preview_and_gap_lookup_stay_indexed_during_an_upgrade() {
    let fixture = Fixture::new();
    let path = fixture.db();
    let source = "harness.fixture";
    let mut store = Store::open(&path).unwrap();
    let mut lifecycle = event("started", "current-agent", 10);
    lifecycle.kind = ObservationKind::Lifecycle {
        state: "running".into(),
        reason_code: None,
    };
    let mut gap = event("gap", "unused", 20);
    gap.identity = ObservationIdentity {
        scope: StoredScope::Source,
        session_id: None,
        worker_id: None,
        turn_id: None,
        operation_id: None,
    };
    gap.kind = ObservationKind::Diagnostic {
        code: "possible_source_gap".into(),
        severity: "warning".into(),
    };
    let noise = (0..2048)
        .map(|index| event(&format!("noise-{index}"), "archive", 1))
        .collect();
    store
        .commit_batch(&batch(source, None, "noise", noise))
        .unwrap();
    store
        .commit_batch(&batch(source, Some("noise"), "start", vec![lifecycle]))
        .unwrap();
    store
        .commit_batch(&batch(source, Some("start"), "gap", vec![gap]))
        .unwrap();

    let args = params![source, i64::MAX];
    let plan = explain(&store, SOURCE_GAP_SEQUENCE_SQL, args);
    assert!(
        plan.contains("SEARCH gap USING INDEX agenturm_source_gaps (source_id=?)"),
        "{plan}"
    );
    let mut statement = store.connection.prepare(SOURCE_GAP_SEQUENCE_SQL).unwrap();
    let gap_sequence: Option<u64> = statement.query_row(args, |row| row.get(0)).unwrap();
    assert!(gap_sequence.is_some());
    assert!(work(&statement).vm < 100);
    drop(statement);

    // Simulate an older process still owning a v34 database. The reader must
    // present selectable sessions without blocking on migration or scanning
    // the source, and must not report Running across the unchecked gap.
    store
        .connection
        .execute_batch("DROP INDEX agenturm_source_gaps; PRAGMA user_version=34;")
        .unwrap();
    let reader = Store::open_read_only(&path).unwrap();
    let mut probe = reader
        .connection
        .prepare(LEGACY_SOURCE_GAP_PROBE_SQL)
        .unwrap();
    let args = params![source, LEGACY_SOURCE_GAP_LIMIT];
    let plan = explain(&reader, LEGACY_SOURCE_GAP_PROBE_SQL, args);
    assert!(
        plan.contains("USING COVERING INDEX agenturm_observations_by_source_time"),
        "{plan}"
    );
    let coverage_known: bool = probe.query_row(args, |row| row.get(0)).unwrap();
    assert!(!coverage_known);
    assert!(work(&probe).vm < 2_000);
    drop(probe);
    let preview = reader.session_roster_preview(1).unwrap();
    assert_eq!(preview.sessions[0].session_id, "current-agent");
    assert!(preview.next_before.is_none());
    let query = SessionQuery::latest(1);
    let page = reader.query_roster_sessions(&query).unwrap();
    assert_eq!(page.snapshot_id, preview.snapshot_id);
    assert!(page.lifecycle_coverage_partial);
    assert!(page.sessions[0].lifecycle.is_none());
    assert!(
        !reader
            .query_sessions(&query)
            .unwrap()
            .lifecycle_coverage_partial
    );
    // Put the interactive page back in cache before the schema-only upgrade.
    assert!(
        reader
            .query_roster_sessions(&query)
            .unwrap()
            .lifecycle_coverage_partial
    );

    drop(store);
    let _writer = Store::open(&path).unwrap();
    let page = reader.query_roster_sessions(&query).unwrap();
    assert_eq!(page.snapshot_id, preview.snapshot_id);
    assert!(!page.lifecycle_coverage_partial);
    assert!(
        page.sessions[0].lifecycle.is_none(),
        "gap invalidates earlier state"
    );
}

fn ms(duration: Duration) -> f64 {
    1000.0 * duration.as_secs_f64()
}

fn median(sorted: &[f64]) -> f64 {
    (sorted[sorted.len() / 2] + sorted[(sorted.len() - 1) / 2]) / 2.0
}
