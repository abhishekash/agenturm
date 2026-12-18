//! Contract, query-plan, ordering, resume and measurement tests for C06
//! compact secondary indexes. Synthetic temporary fixtures only.

use super::{
    CompactPage, CompactPageRow, IndexError, SOURCE_METADATA_PAGE_ROWS, query_time_page,
    query_time_page_with_work,
};
use crate::v2_admission;
use agenturm_kernel::{ExtensionId, ObservationPosition, ReadSnapshot};
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);
static NEXT_BATCH: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let base = Path::new("/tmp/opencode/agenturm-v2-c06-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
    }

    fn db(&self, label: &str) -> PathBuf {
        self.root.join(format!("{label}.sqlite"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_compact_database(db: &Path) -> Connection {
    let connection = Connection::open(db).expect("open synthetic compact database");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL fixture journal");
    connection
        .pragma_update(None, "synchronous", "NORMAL")
        .expect("configure fixture sync");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable fixture foreign keys");
    v2_admission::create_schema(&connection).expect("create real C05 compact schema");
    v2_admission::validate_schema(&connection).expect("validate real C05 compact schema");
    connection
}

#[derive(Clone, Debug)]
struct SeedRow {
    source: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
    session: Option<String>,
    worker: Option<String>,
    turn: Option<String>,
    operation: Option<String>,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
}

impl SeedRow {
    fn activity(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self {
            source: source.to_owned(),
            event_id: event.to_owned(),
            revision: 0,
            observed_at_unix_ns: at,
            session: session.map(str::to_owned),
            worker: None,
            turn: None,
            operation: None,
            kind_json: r#"{"kind":"activity","category":"work"}"#.to_owned(),
            kind_code: crate::v2_kind::KIND_CODE_ACTIVITY,
            state_code: None,
        }
    }

    fn revision(mut self, revision: u32) -> Self {
        self.revision = revision;
        self
    }

    fn kind(mut self, kind_json: &str, kind_code: i64, state_code: Option<i64>) -> Self {
        self.kind_json = kind_json.to_owned();
        self.kind_code = kind_code;
        self.state_code = state_code;
        self
    }

    fn lifecycle(
        source: &str,
        event: &str,
        session: &str,
        at: u64,
        worker: Option<&str>,
        turn: Option<&str>,
    ) -> Self {
        let mut row = Self::activity(source, event, Some(session), at).kind(
            r#"{"kind":"lifecycle","state":"running","reason_code":null}"#,
            crate::v2_kind::KIND_CODE_LIFECYCLE,
            Some(crate::v2_kind::STATE_CODE_RUNNING),
        );
        row.worker = worker.map(str::to_owned);
        row.turn = turn.map(str::to_owned);
        row
    }

    fn relationship(source: &str, event: &str, session: &str, at: u64) -> Self {
        Self::activity(source, event, Some(session), at).kind(
            r#"{"kind":"relationship","relationship_kind":"spawned","parent_session_id":"parent"}"#,
            crate::v2_kind::KIND_CODE_RELATIONSHIP,
            None,
        )
    }

    fn diagnostic_gap(source: &str, event: &str, at: u64) -> Self {
        Self::activity(source, event, None, at).kind(
            r#"{"kind":"diagnostic","code":"possible_source_gap","severity":"warning"}"#,
            crate::v2_kind::KIND_CODE_DIAGNOSTIC,
            None,
        )
    }

    fn usage(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"usage","input_tokens":1}"#,
            crate::v2_kind::KIND_CODE_USAGE,
            None,
        )
    }

    fn span_usage(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"span_token_usage","input_tokens":1}"#,
            crate::v2_kind::KIND_CODE_SPAN_TOKEN_USAGE,
            None,
        )
    }

    fn trace_span(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"trace_span","trace_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            crate::v2_kind::KIND_CODE_TRACE_SPAN,
            None,
        )
    }

    fn trace_progress(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"trace_progress","trace_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            crate::v2_kind::KIND_CODE_TRACE_PROGRESS,
            None,
        )
    }

    fn mcp_call(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"mcp_call"}"#,
            crate::v2_kind::KIND_CODE_MCP_CALL,
            None,
        )
    }

    fn metric_point(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"metric_point","series":{"id":"series-1"}}"#,
            crate::v2_kind::KIND_CODE_METRIC_POINT,
            None,
        )
    }

    fn metric_descriptor(source: &str, event: &str, session: Option<&str>, at: u64) -> Self {
        Self::activity(source, event, session, at).kind(
            r#"{"kind":"metric_descriptor","series_id":"series-1","description":"fixture"}"#,
            crate::v2_kind::KIND_CODE_METRIC_DESCRIPTOR,
            None,
        )
    }
}

fn seed_rows(connection: &Connection, source_order: &[&str], rows: &[SeedRow]) -> i64 {
    let transaction = connection
        .unchecked_transaction()
        .expect("begin synthetic seed transaction");
    let mut sources = BTreeMap::<String, crate::v2_identity::SourceKey>::new();
    for source in source_order {
        let key =
            crate::v2_identity::intern_source(&transaction, source).expect("intern ordered source");
        sources.insert((*source).to_owned(), key);
    }
    for row in rows {
        if !sources.contains_key(&row.source) {
            let key = crate::v2_identity::intern_source(&transaction, &row.source)
                .expect("intern source");
            sources.insert(row.source.clone(), key);
        }
    }
    let mut sessions = BTreeMap::<(String, String), i64>::new();
    for row in rows {
        let Some(session) = row.session.as_deref() else {
            continue;
        };
        let key = (row.source.clone(), session.to_owned());
        sessions.entry(key).or_insert_with(|| {
            let source_key = *sources.get(&row.source).expect("source was interned");
            crate::v2_identity::intern_session(&transaction, source_key, session)
                .expect("intern session")
                .sql_value()
        });
    }
    let sequence: i64;
    if rows.is_empty() {
        sequence = transaction
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
                [],
                |row| row.get(0),
            )
            .expect("read history head");
    } else {
        let next: i64 = transaction
            .query_row(
                "SELECT COALESCE(MAX(sequence), 0) + 1 FROM agenturm_history_batches",
                [],
                |row| row.get(0),
            )
            .expect("allocate history sequence");
        sequence = next;
        let batch_id = NEXT_BATCH.fetch_add(1, Ordering::Relaxed);
        let request_id = format!("c06-seed-{batch_id}");
        let source_id = rows[0].source.as_str();
        transaction
            .execute(
                "INSERT INTO agenturm_ingest_receipts
                    (request_id, source_id, batch_digest, event_count)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    request_id,
                    source_id,
                    [0u8; 32].as_slice(),
                    i64::try_from(rows.len()).expect("row count")
                ],
            )
            .expect("insert synthetic receipt");
        transaction
            .execute(
                "INSERT INTO agenturm_history_batches
                    (sequence, request_id, admitted_at_unix_ns)
                 VALUES (?1, ?2, 0)",
                params![next, request_id],
            )
            .expect("insert synthetic history batch");
        let mut insert = transaction
            .prepare(
                "INSERT INTO agenturm_observations
                    (source_key, event_id, revision, history_sequence, event_digest,
                     scope, session_key, worker_id, turn_id, operation_id,
                     observed_at_unix_ns, kind_json, kind_code, state_code)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )
            .expect("prepare synthetic observation insert");
        for row in rows {
            let source_key = sources
                .get(&row.source)
                .expect("source was interned")
                .sql_value();
            let session_key = row.session.as_ref().map(|session| {
                *sessions
                    .get(&(row.source.clone(), session.clone()))
                    .expect("session was interned")
            });
            let scope = if session_key.is_some() {
                "session"
            } else {
                "source"
            };
            insert
                .execute(params![
                    source_key,
                    row.event_id,
                    i64::from(row.revision),
                    sequence,
                    [0x5Au8; 32].as_slice(),
                    scope,
                    session_key,
                    row.worker,
                    row.turn,
                    row.operation,
                    i64::try_from(row.observed_at_unix_ns).expect("fixture timestamp"),
                    row.kind_json,
                    row.kind_code,
                    row.state_code,
                ])
                .expect("insert synthetic observation");
        }
        drop(insert);
    }
    transaction.commit().expect("commit synthetic seed");
    sequence
}

fn ascending_sort(rows: &mut [CompactPageRow]) {
    rows.sort_by(|left, right| {
        left.observed_at_unix_ns
            .cmp(&right.observed_at_unix_ns)
            .then_with(|| left.source_id.as_bytes().cmp(right.source_id.as_bytes()))
            .then_with(|| left.event_id.as_bytes().cmp(right.event_id.as_bytes()))
            .then_with(|| left.revision.cmp(&right.revision))
    });
}

fn snapshot(watermark: i64) -> ReadSnapshot {
    ReadSnapshot::from(u64::try_from(watermark).expect("nonnegative watermark"))
}

fn walk_pages(
    connection: &Connection,
    watermark: i64,
    harness_id: Option<&str>,
    session_id: Option<&str>,
    allowed: Option<&BTreeSet<ExtensionId>>,
    limit: usize,
) -> Vec<CompactPage> {
    let mut pages = Vec::new();
    let mut before: Option<ObservationPosition> = None;
    let snapshot_id = snapshot(watermark);
    for _ in 0..4096 {
        let page = query_time_page(
            connection,
            watermark,
            harness_id,
            session_id,
            allowed,
            before.as_ref(),
            limit,
        )
        .expect("query compact page");
        let next = page.older_position(snapshot_id);
        pages.push(page);
        match next {
            Some(position) => before = Some(position),
            None => return pages,
        }
    }
    panic!("pagination did not terminate within bounded page count");
}

#[test]
fn v2_c06_ties() {
    let scratch = Scratch::new("ties");
    let db = scratch.db("ties");
    let connection = open_compact_database(&db);
    // Allocate internal source keys in reverse external order: source-d gets
    // key 1 and source-a gets key 4. Ordering by source_key would reverse the
    // required external source-string order and must never be used.
    let sources = [
        "fixture.tie-d",
        "fixture.tie-c",
        "fixture.tie-b",
        "fixture.tie-a",
    ];
    let order = [sources[0], sources[1], sources[2], sources[3]];
    let mut rows = Vec::with_capacity(4096);
    let timestamp = 7_777_777_777u64;
    for source in sources {
        for index in 0..1024usize {
            let event_id = format!("tie-event-{:04}", index / 2);
            rows.push(
                SeedRow::activity(source, &event_id, Some("tie-session"), timestamp)
                    .revision((index % 2) as u32),
            );
        }
    }
    assert_eq!(rows.len(), 4096);
    let watermark = seed_rows(&connection, &order, &rows);
    super::install_indexes(&connection).expect("install compact indexes");

    let keys: Vec<(String, i64)> = connection
        .prepare("SELECT source_id, source_key FROM agenturm_v2_source_keys")
        .unwrap()
        .query_map([], |row| {
            let bytes: Vec<u8> = row.get(0)?;
            Ok((String::from_utf8(bytes).unwrap(), row.get(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let mut by_external = keys.clone();
    by_external.sort_by(|left, right| right.0.cmp(&left.0));
    let mut by_key_ascending = keys;
    by_key_ascending.sort_by_key(|(_, key)| *key);
    assert_eq!(
        by_external
            .iter()
            .map(|(s, _)| s.as_str())
            .collect::<Vec<_>>(),
        vec![
            "fixture.tie-d",
            "fixture.tie-c",
            "fixture.tie-b",
            "fixture.tie-a"
        ]
    );
    // External ascending is a,b,c,d; reverse key allocation interns d,c,b,a
    // first, so ascending key order is the reverse external order. Ordering
    // equal timestamps by source_key DESC would therefore emit a,b,c,d.
    assert_eq!(
        by_key_ascending
            .iter()
            .map(|(s, _)| s.as_str())
            .collect::<Vec<_>>(),
        vec![
            "fixture.tie-d",
            "fixture.tie-c",
            "fixture.tie-b",
            "fixture.tie-a"
        ],
        "internal key allocation must be the reverse of the external test order"
    );
    let mut by_key_descending = by_key_ascending.clone();
    by_key_descending.sort_by_key(|left| std::cmp::Reverse(left.1));
    assert_ne!(
        by_key_descending
            .iter()
            .map(|(s, _)| s.as_str())
            .collect::<Vec<_>>(),
        by_external
            .iter()
            .map(|(s, _)| s.as_str())
            .collect::<Vec<_>>()
    );

    let pages = walk_pages(&connection, watermark, None, None, None, 64);
    assert_eq!(pages.len(), 64, "4096 rows at page size 64");
    for page in &pages {
        let mut ascending = page.rows.clone();
        ascending_sort(&mut ascending);
        assert_eq!(page.rows, ascending, "each page is chronological");
    }
    let mut observed = Vec::new();
    for page in pages.iter().rev() {
        observed.extend(page.rows.iter().cloned());
    }
    assert_eq!(observed.len(), 4096);
    let mut expected = rows
        .iter()
        .map(|row| CompactPageRow {
            source_id: row.source.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
            observed_at_unix_ns: row.observed_at_unix_ns,
            session_id: row.session.clone(),
            kind_code: row.kind_code,
            state_code: row.state_code,
            history_sequence: watermark,
        })
        .collect::<Vec<_>>();
    ascending_sort(&mut expected);
    assert_eq!(
        observed, expected,
        "pagination must equal exact external ascending order"
    );
    let unique: BTreeSet<_> = observed
        .iter()
        .map(|row| (row.source_id.clone(), row.event_id.clone(), row.revision))
        .collect();
    assert_eq!(
        unique.len(),
        4096,
        "each equal-timestamp row appears exactly once"
    );
    // Cursor contract reuses ObservationPosition field semantics exactly.
    let snapshot_id = snapshot(watermark);
    let page = query_time_page(&connection, watermark, None, None, None, None, 64).unwrap();
    let position = page
        .older_position(snapshot_id)
        .expect("first page has cursor");
    let value = serde_json::to_value(&position).expect("serialize cursor");
    let object = value.as_object().expect("cursor object");
    let keys: BTreeSet<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "observed_at_unix_ns",
            "harness_id",
            "event_id",
            "revision",
            "snapshot_id"
        ])
    );
    assert_eq!(position.observed_at_unix_ns, timestamp);
    assert_eq!(position.snapshot_id, snapshot_id);

    // The bounded per-source SQL behind the merge keeps equal-timestamp
    // handling index-only with no temporary sort.
    let tie_source_key = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            [b"fixture.tie-a".as_slice()],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    let tie_params = [
        Value::Integer(tie_source_key),
        Value::Integer(watermark),
        Value::Integer(65),
    ];
    let tie_plan = explain_plan(&connection, super::SOURCE_PAGE_SQL, &tie_params);
    assert_indexed_plan(&tie_plan, super::BY_SOURCE_TIME_INDEX_NAME);
    let (tie_rows, tie_work) = run_work(&connection, super::SOURCE_PAGE_SQL, &tie_params);
    assert_eq!(tie_rows.len(), 65);
    assert_bounded_work(tie_work, 64, 20_000);
    println!("v2_c06_ties bounded-tie plan={tie_plan} work={tie_work:?}");
}

#[test]
fn v2_c06_scope() {
    let scratch = Scratch::new("scope");
    let db = scratch.db("scope");
    let connection = open_compact_database(&db);
    let sources = [
        "fixture.scope-f",
        "fixture.scope-b",
        "fixture.scope-e",
        "fixture.scope-a",
        "fixture.scope-d",
        "fixture.scope-c",
    ];
    let mut rows = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for index in 0..90usize {
            let session = if index % 5 == 0 {
                None
            } else {
                Some(format!("scope-session-{}", index % 3))
            };
            let timestamp = 1_000_000u64 + (index as u64 / 3);
            let mut row = SeedRow::activity(
                source,
                &format!("scope-event-{:02}-{:03}", source_index, index),
                session.as_deref(),
                timestamp,
            );
            if index % 7 == 0 {
                row = row.revision(1);
            }
            if index % 11 == 0 {
                row.kind_code = crate::v2_kind::KIND_CODE_USAGE;
                row.kind_json = r#"{"kind":"usage","input_tokens":1}"#.to_owned();
            }
            rows.push(row);
        }
    }
    let watermark = seed_rows(&connection, &sources, &rows);
    super::install_indexes(&connection).expect("install compact indexes");

    let allowed: BTreeSet<ExtensionId> = ["fixture.scope-b", "fixture.scope-d", "fixture.scope-f"]
        .into_iter()
        .map(|source| ExtensionId::parse(source).unwrap())
        .collect();
    let pages = walk_pages(&connection, watermark, None, None, Some(&allowed), 13);
    let observed = pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    let mut expected = rows
        .iter()
        .filter(|row| allowed.iter().any(|source| source.as_str() == row.source))
        .map(|row| CompactPageRow {
            source_id: row.source.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
            observed_at_unix_ns: row.observed_at_unix_ns,
            session_id: row.session.clone(),
            kind_code: row.kind_code,
            state_code: row.state_code,
            history_sequence: watermark,
        })
        .collect::<Vec<_>>();
    ascending_sort(&mut expected);
    assert_eq!(
        observed, expected,
        "authorized mixed sources must match oracle"
    );
    assert!(observed.iter().all(|row| {
        allowed
            .iter()
            .any(|source| source.as_str() == row.source_id)
    }));

    // Source-scoped view matches the source-filtered oracle.
    let source = "fixture.scope-d";
    let source_pages = walk_pages(&connection, watermark, Some(source), None, None, 7);
    let source_observed = source_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    let mut source_expected = expected
        .iter()
        .filter(|row| row.source_id == source)
        .cloned()
        .collect::<Vec<_>>();
    ascending_sort(&mut source_expected);
    assert_eq!(source_observed, source_expected);
    assert!(source_observed.iter().all(|row| row.source_id == source));

    // Session-scoped view matches the source/session oracle and does not widen
    // to the other authorized sources.
    let session_source = "fixture.scope-b";
    let session = "scope-session-1";
    let session_pages = walk_pages(
        &connection,
        watermark,
        Some(session_source),
        Some(session),
        None,
        5,
    );
    let session_observed = session_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    let mut session_expected = expected
        .iter()
        .filter(|row| row.source_id == session_source && row.session_id.as_deref() == Some(session))
        .cloned()
        .collect::<Vec<_>>();
    ascending_sort(&mut session_expected);
    assert_eq!(session_observed, session_expected);

    // Session-only reads merge matching sessions across the authorized mixed
    // sources without treating internal session keys as global order.
    let session_only_pages = walk_pages(
        &connection,
        watermark,
        None,
        Some(session),
        Some(&allowed),
        5,
    );
    let session_only_observed = session_only_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    let mut session_only_expected = expected
        .iter()
        .filter(|row| row.session_id.as_deref() == Some(session))
        .cloned()
        .collect::<Vec<_>>();
    ascending_sort(&mut session_only_expected);
    assert_eq!(session_only_observed, session_only_expected);

    // Empty/unauthorized scopes never leak rows.
    let denied = walk_pages(
        &connection,
        watermark,
        Some("fixture.scope-a"),
        None,
        Some(&allowed),
        7,
    );
    assert!(denied.iter().all(|page| page.rows.is_empty()));
    let empty_allowed = BTreeSet::new();
    let empty = walk_pages(&connection, watermark, None, None, Some(&empty_allowed), 7);
    assert!(empty.iter().all(|page| page.rows.is_empty()));
    let unknown = walk_pages(
        &connection,
        watermark,
        Some("fixture.scope-missing"),
        None,
        None,
        7,
    );
    assert!(unknown.iter().all(|page| page.rows.is_empty()));
}

#[test]
fn v2_c06_many_sources() {
    let scratch = Scratch::new("many-sources");
    let db = scratch.db("many");
    let connection = open_compact_database(&db);
    let source_count = 300usize;
    let source_names: Vec<String> = (0..source_count)
        .map(|index| format!("fixture.many-{index:04}"))
        .collect();
    let mut rows = Vec::new();
    for source in &source_names {
        for (event_index, timestamp) in [(0usize, 10_000u64), (1, 5_000), (2, 1_000)] {
            rows.push(SeedRow::activity(
                source,
                &format!("many-event-{event_index}"),
                Some("many-session"),
                timestamp,
            ));
        }
    }
    // Allocate internal source keys in reverse external order as well.
    let reverse_order: Vec<&str> = source_names.iter().rev().map(String::as_str).collect();
    let watermark = seed_rows(&connection, &reverse_order, &rows);
    super::install_indexes(&connection).expect("install compact indexes");
    let snapshot_id = snapshot(watermark);

    // Global page of 8 rows over 300 candidate sources: one head seek per
    // candidate source and at most `limit` lazy successor seeks, never
    // `sources * (limit + 1)` eager fetches.
    let limit = 8usize;
    let (first, first_work) =
        query_time_page_with_work(&connection, watermark, None, None, None, None, limit)
            .expect("query many-source first page");
    assert_eq!(first.rows.len(), limit);
    assert!(first.has_more);
    let first_sources: Vec<&str> = first
        .rows
        .iter()
        .map(|row| row.source_id.as_str())
        .collect();
    assert_eq!(
        first_sources,
        vec![
            "fixture.many-0292",
            "fixture.many-0293",
            "fixture.many-0294",
            "fixture.many-0295",
            "fixture.many-0296",
            "fixture.many-0297",
            "fixture.many-0298",
            "fixture.many-0299",
        ]
    );
    assert_eq!(first_work.source_metadata_rows, source_count);
    assert_eq!(first_work.source_lookups, 0);
    assert!(first_work.source_pages <= source_count.div_ceil(SOURCE_METADATA_PAGE_ROWS) + 1);
    assert_eq!(
        first_work.source_pages,
        source_count.div_ceil(SOURCE_METADATA_PAGE_ROWS)
    );
    assert_eq!(first_work.head_seeks, source_count);
    assert!(first_work.next_seeks <= limit);
    assert_eq!(first_work.next_seeks, limit);
    assert!(
        first_work.observation_rows_fetched <= source_count + limit,
        "lazy merge fetched {} rows for S={source_count} L={limit}",
        first_work.observation_rows_fetched
    );
    assert_eq!(
        first_work.observation_rows_fetched,
        first_work.head_seeks + first_work.next_seeks
    );
    assert!(first_work.observation_rows_fetched < source_count * (limit + 1));
    assert!(first_work.peak_open_streams <= source_count);
    assert_eq!(first_work.returned_rows, limit);
    let dictionary_params = [Value::Integer(SOURCE_METADATA_PAGE_ROWS as i64)];
    let (dictionary_rows, dictionary_work) = run_work(
        &connection,
        super::SOURCE_DICTIONARY_FIRST_PAGE_SQL,
        &dictionary_params,
    );
    assert_eq!(dictionary_rows.len(), SOURCE_METADATA_PAGE_ROWS);
    assert_eq!(dictionary_work.sort, 0);
    assert!(
        dictionary_work.fullscan_steps <= SOURCE_METADATA_PAGE_ROWS as i32 + 1,
        "source dictionary page scan must be bounded by page size: {dictionary_work:?}"
    );
    println!(
        "v2_c06_many_sources first-page sources={source_count} limit={limit} work={first_work:?} rows_fetched_bound={} eager_bound={} dictionary_work={dictionary_work:?}",
        source_count + limit,
        source_count * (limit + 1)
    );

    let cursor = first
        .older_position(snapshot_id)
        .expect("first page exposes cursor");
    let (second, second_work) = query_time_page_with_work(
        &connection,
        watermark,
        None,
        None,
        None,
        Some(&cursor),
        limit,
    )
    .expect("query many-source second page");
    assert_eq!(second.rows.len(), limit);
    assert!(second.has_more);
    let second_sources: Vec<&str> = second
        .rows
        .iter()
        .map(|row| row.source_id.as_str())
        .collect();
    assert_eq!(
        second_sources,
        vec![
            "fixture.many-0284",
            "fixture.many-0285",
            "fixture.many-0286",
            "fixture.many-0287",
            "fixture.many-0288",
            "fixture.many-0289",
            "fixture.many-0290",
            "fixture.many-0291",
        ]
    );
    assert_eq!(second_work.source_metadata_rows, source_count);
    assert_eq!(second_work.head_seeks, source_count);
    assert!(second_work.next_seeks <= limit);
    assert!(second_work.observation_rows_fetched <= source_count + limit);

    // Authorized scope must use point lookups only for allowed sources and
    // never inspect the other 295 source metadata rows.
    let allowed_ids = [
        "fixture.many-0001",
        "fixture.many-0002",
        "fixture.many-0100",
        "fixture.many-0200",
        "fixture.many-0299",
    ];
    let allowed: BTreeSet<ExtensionId> = allowed_ids
        .into_iter()
        .map(|source| ExtensionId::parse(source).unwrap())
        .collect();
    let allowed_limit = 4usize;
    let (allowed_page, allowed_work) = query_time_page_with_work(
        &connection,
        watermark,
        None,
        None,
        Some(&allowed),
        None,
        allowed_limit,
    )
    .expect("query many-source authorized subset");
    assert_eq!(allowed_page.rows.len(), allowed_limit);
    assert!(allowed_page.has_more);
    let allowed_sources: Vec<&str> = allowed_page
        .rows
        .iter()
        .map(|row| row.source_id.as_str())
        .collect();
    assert_eq!(
        allowed_sources,
        vec![
            "fixture.many-0002",
            "fixture.many-0100",
            "fixture.many-0200",
            "fixture.many-0299",
        ]
    );
    assert!(allowed_page.rows.iter().all(|row| {
        allowed
            .iter()
            .any(|source| source.as_str() == row.source_id)
    }));
    assert_eq!(allowed_work.source_pages, 0);
    assert_eq!(allowed_work.source_lookups, allowed_ids.len());
    assert_eq!(allowed_work.source_metadata_rows, allowed_ids.len());
    assert_eq!(allowed_work.head_seeks, allowed_ids.len());
    assert!(allowed_work.next_seeks <= allowed_limit);
    assert!(
        allowed_work.observation_rows_fetched <= allowed_ids.len() + allowed_limit,
        "authorized lazy merge work={allowed_work:?}"
    );
    assert!(allowed_work.peak_open_streams <= allowed_ids.len());
    println!("v2_c06_many_sources allowed-subset work={allowed_work:?}");

    let empty_allowed = BTreeSet::new();
    let (empty_page, empty_work) = query_time_page_with_work(
        &connection,
        watermark,
        None,
        None,
        Some(&empty_allowed),
        None,
        limit,
    )
    .expect("query empty authorization scope");
    assert!(empty_page.rows.is_empty());
    assert_eq!(empty_work.source_lookups, 0);
    assert_eq!(empty_work.source_metadata_rows, 0);
    assert_eq!(empty_work.source_pages, 0);
    assert_eq!(empty_work.head_seeks, 0);
    assert_eq!(empty_work.observation_rows_fetched, 0);
    let (denied_page, denied_work) = query_time_page_with_work(
        &connection,
        watermark,
        Some("fixture.many-0003"),
        None,
        Some(&allowed),
        None,
        limit,
    )
    .expect("query unauthorized harness scope");
    assert!(denied_page.rows.is_empty());
    assert_eq!(denied_work.source_lookups, 0);
    assert_eq!(denied_work.source_metadata_rows, 0);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Work {
    fullscan_steps: i32,
    sort: i32,
    vm_steps: i32,
}

fn explain_plan(connection: &Connection, sql: &str, params: &[Value]) -> String {
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("prepare explain query plan");
    let rows = statement
        .query_map(params_from_iter(params.iter().cloned()), |row| {
            row.get::<_, String>(3)
        })
        .expect("explain query plan rows");
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect explanation")
        .join("\n")
}

fn value_from_ref(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::Integer(number),
        ValueRef::Real(number) => Value::Real(number),
        ValueRef::Text(bytes) => Value::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
    }
}

fn run_work(connection: &Connection, sql: &str, params: &[Value]) -> (Vec<Vec<Value>>, Work) {
    let mut statement = connection.prepare(sql).expect("prepare work query");
    let rows = statement
        .query_map(params_from_iter(params.iter().cloned()), |row| {
            let mut values = Vec::new();
            for index in 0..row.as_ref().column_count() {
                values.push(value_from_ref(row.get_ref(index)?));
            }
            Ok(values)
        })
        .expect("query work rows");
    let collected = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect work rows");
    let work = Work {
        fullscan_steps: statement.get_status(rusqlite::StatementStatus::FullscanStep),
        sort: statement.get_status(rusqlite::StatementStatus::Sort),
        vm_steps: statement.get_status(rusqlite::StatementStatus::VmStep),
    };
    (collected, work)
}

fn assert_indexed_plan(plan: &str, index: &str) {
    assert!(
        plan.contains(index),
        "expected query plan to use {index}:\n{plan}"
    );
    assert!(
        !plan.contains("TEMP B-TREE"),
        "query plan must not build a temporary B-tree:\n{plan}"
    );
    for line in plan.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("SCAN ") {
            assert!(
                rest.contains("USING INDEX") || rest.contains("USING COVERING INDEX"),
                "full table scan in query plan:\n{plan}"
            );
        }
    }
}

fn assert_bounded_work(work: Work, limit: usize, max_vm_steps: i32) {
    assert_eq!(
        work.sort, 0,
        "query must not use a temporary sort: {work:?}"
    );
    assert!(
        work.fullscan_steps <= limit as i32 + 1,
        "unbounded fullscan steps: {work:?} limit={limit}"
    );
    assert!(
        work.vm_steps < max_vm_steps,
        "query VM steps exceed bound: {work:?} bound={max_vm_steps}"
    );
}

fn assert_true_empty_table_plans(connection: &Connection, watermark: i64) {
    let watermark_i = Value::Integer(watermark);
    let limit_i = Value::Integer(64);
    let source_i = Value::Integer(1);
    let session_i = Value::Integer(1);
    let trace_id = Value::Text("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned());
    let series_i = Value::Text("series-1".to_owned());
    let cases: Vec<(&str, &str, Vec<Value>, usize)> = vec![
        (
            super::BY_TIME_INDEX_NAME,
            super::LATEST_TIME_SQL,
            vec![watermark_i.clone()],
            0,
        ),
        (
            "agenturm_v2_source_keys_by_value",
            super::SOURCE_DICTIONARY_FIRST_PAGE_SQL,
            vec![Value::Integer(super::SOURCE_METADATA_PAGE_ROWS as i64)],
            0,
        ),
        (
            "agenturm_v2_source_keys_by_value",
            super::SOURCE_DICTIONARY_PAGE_SQL,
            vec![Value::Blob(b"fixture.plan-z".to_vec()), limit_i.clone()],
            0,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_SQL,
            vec![source_i.clone(), watermark_i.clone(), limit_i.clone()],
            0,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_CURSOR_SQL,
            vec![
                source_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                Value::Text("empty-event".to_owned()),
                Value::Integer(0),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_BEFORE_TIME_SQL,
            vec![
                source_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_THROUGH_TIME_SQL,
            vec![
                source_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::BY_SESSION_INDEX_NAME,
            super::SESSION_PAGE_SQL,
            vec![session_i.clone(), watermark_i.clone(), limit_i.clone()],
            0,
        ),
        (
            super::BY_SESSION_INDEX_NAME,
            super::SESSION_PAGE_CURSOR_SQL,
            vec![
                session_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                Value::Text("empty-event".to_owned()),
                Value::Integer(0),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::BY_SESSION_INDEX_NAME,
            super::SESSION_PAGE_BEFORE_TIME_SQL,
            vec![
                session_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::BY_SESSION_INDEX_NAME,
            super::SESSION_PAGE_THROUGH_TIME_SQL,
            vec![
                session_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_000_000),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::SESSION_FACTS_INDEX_NAME,
            super::SESSION_FACT_SQL,
            vec![
                session_i.clone(),
                watermark_i.clone(),
                Value::Integer(crate::v2_kind::KIND_CODE_LIFECYCLE),
            ],
            0,
        ),
        (
            super::WORKER_LIFECYCLE_INDEX_NAME,
            super::WORKER_LIFECYCLE_SQL,
            vec![session_i.clone(), watermark_i.clone()],
            0,
        ),
        (
            super::SOURCE_GAP_INDEX_NAME,
            super::SOURCE_GAP_SQL,
            vec![source_i.clone(), watermark_i.clone()],
            1,
        ),
        (
            super::TRACE_INDEX_NAME,
            super::TRACE_PAGE_SQL,
            vec![source_i.clone(), watermark_i.clone(), limit_i.clone()],
            0,
        ),
        (
            super::MCP_INDEX_NAME,
            super::MCP_PAGE_SQL,
            vec![source_i.clone(), watermark_i.clone(), limit_i.clone()],
            0,
        ),
        (
            super::USAGE_INDEX_NAME,
            super::USAGE_PAGE_SQL,
            vec![
                source_i.clone(),
                watermark_i.clone(),
                Value::Integer(0),
                Value::Integer(3_000_000),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::METRIC_POINTS_INDEX_NAME,
            super::METRIC_POINTS_SQL,
            vec![
                source_i.clone(),
                series_i.clone(),
                watermark_i.clone(),
                limit_i.clone(),
            ],
            0,
        ),
        (
            super::METRIC_DESCRIPTOR_INDEX_NAME,
            super::METRIC_DESCRIPTOR_SQL,
            vec![source_i.clone(), series_i.clone(), watermark_i.clone()],
            0,
        ),
        (
            super::TRACE_LOOKUP_INDEX_NAME,
            super::TRACE_LOOKUP_SQL,
            vec![source_i.clone(), trace_id],
            0,
        ),
    ];
    for (index_name, sql, params, expected_rows) in cases {
        let plan = explain_plan(connection, sql, &params);
        assert_indexed_plan(&plan, index_name);
        let (rows, work) = run_work(connection, sql, &params);
        assert_eq!(
            rows.len(),
            expected_rows,
            "empty-table rows for {index_name}"
        );
        assert_bounded_work(work, 64, 1_000);
        println!(
            "v2_c06_plans empty-table {index_name} plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }
}

fn populated_plan_fixture(connection: &Connection) -> i64 {
    let sources = [
        "fixture.plan-a",
        "fixture.plan-b",
        "fixture.plan-c",
        "fixture.plan-d",
    ];
    let mut rows = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for index in 0..120usize {
            let timestamp = 2_000_000u64 + (index as u64) * 3 + source_index as u64;
            rows.push(SeedRow::activity(
                source,
                &format!("plan-activity-{:02}-{:04}", source_index, index),
                Some(&format!("plan-session-{source_index}")),
                timestamp,
            ));
        }
    }
    let source_a = sources[0];
    rows.push(SeedRow::lifecycle(
        source_a,
        "plan-life-1",
        "plan-session-0",
        2_100_001,
        None,
        None,
    ));
    rows.push(SeedRow::lifecycle(
        source_a,
        "plan-life-2",
        "plan-session-0",
        2_100_002,
        None,
        None,
    ));
    rows.push(SeedRow::relationship(
        source_a,
        "plan-rel-1",
        "plan-session-0",
        2_100_003,
    ));
    rows.push(SeedRow::lifecycle(
        source_a,
        "plan-worker-1",
        "plan-session-0",
        2_100_004,
        Some("worker-1"),
        Some("turn-1"),
    ));
    rows.push(SeedRow::diagnostic_gap(source_a, "plan-gap-1", 2_100_005));
    rows.push(SeedRow::trace_span(
        source_a,
        "plan-trace-1",
        Some("plan-session-0"),
        2_100_006,
    ));
    rows.push(SeedRow::trace_progress(
        source_a,
        "plan-trace-2",
        Some("plan-session-0"),
        2_100_007,
    ));
    rows.push(SeedRow::span_usage(
        source_a,
        "plan-span-usage-1",
        None,
        2_100_008,
    ));
    rows.push(SeedRow::mcp_call(
        source_a,
        "plan-mcp-1",
        Some("plan-session-0"),
        2_100_009,
    ));
    rows.push(SeedRow::usage(
        source_a,
        "plan-usage-1",
        Some("plan-session-0"),
        2_100_010,
    ));
    rows.push(SeedRow::usage(
        sources[1],
        "plan-usage-2",
        Some("plan-session-1"),
        2_100_011,
    ));
    rows.push(SeedRow::trace_span(
        sources[1],
        "plan-trace-3",
        Some("plan-session-1"),
        2_100_012,
    ));
    rows.push(SeedRow::metric_point(
        source_a,
        "plan-metric-point-1",
        Some("plan-session-0"),
        2_100_013,
    ));
    rows.push(SeedRow::metric_descriptor(
        source_a,
        "plan-metric-desc-1",
        Some("plan-session-0"),
        2_100_014,
    ));
    // Source c intentionally has only activity rows, so all sparse
    // projections are empty for it while the normal source-time page is not.
    seed_rows(connection, &sources, &rows)
}

#[test]
fn v2_c06_plans() {
    let scratch = Scratch::new("plans");
    let db = scratch.db("plans");
    let connection = open_compact_database(&db);
    let watermark = populated_plan_fixture(&connection);
    super::install_indexes(&connection).expect("install compact indexes");
    let keys: BTreeMap<String, i64> = connection
        .prepare("SELECT source_id, source_key FROM agenturm_v2_source_keys")
        .unwrap()
        .query_map([], |row| {
            let bytes: Vec<u8> = row.get(0)?;
            Ok((String::from_utf8(bytes).unwrap(), row.get(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .into_iter()
        .collect();
    let source_a = keys["fixture.plan-a"];
    let source_b = keys["fixture.plan-b"];
    let source_empty = keys["fixture.plan-c"];
    let source_absent = source_empty + 100_000;
    let session_key: i64 = connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys WHERE session_id = ?1",
            [b"plan-session-0".as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let source_a_i = Value::Integer(source_a);
    let watermark_i = Value::Integer(watermark);
    let limit_i = Value::Integer(64);

    // External source ordering uses paged keyset reads over the dictionary
    // unique index rather than a temporary sort or eager full dictionary load.
    let dictionary_limit = Value::Integer(super::SOURCE_METADATA_PAGE_ROWS as i64);
    let first_page_plan = explain_plan(
        &connection,
        super::SOURCE_DICTIONARY_FIRST_PAGE_SQL,
        std::slice::from_ref(&dictionary_limit),
    );
    assert_indexed_plan(&first_page_plan, "agenturm_v2_source_keys_by_value");
    let (first_page_rows, first_page_work) = run_work(
        &connection,
        super::SOURCE_DICTIONARY_FIRST_PAGE_SQL,
        std::slice::from_ref(&dictionary_limit),
    );
    assert_eq!(first_page_rows.len(), 4);
    assert_eq!(first_page_work.sort, 0);
    assert!(first_page_work.fullscan_steps <= 5);
    assert!(first_page_work.vm_steps < 1_000);
    let dictionary_page_params = [
        Value::Blob(b"fixture.plan-c".to_vec()),
        dictionary_limit.clone(),
    ];
    let page_plan = explain_plan(
        &connection,
        super::SOURCE_DICTIONARY_PAGE_SQL,
        &dictionary_page_params,
    );
    assert_indexed_plan(&page_plan, "agenturm_v2_source_keys_by_value");
    let (page_rows, page_work) = run_work(
        &connection,
        super::SOURCE_DICTIONARY_PAGE_SQL,
        &dictionary_page_params,
    );
    assert_eq!(page_rows.len(), 2);
    assert_eq!(page_work.sort, 0);
    assert!(page_work.fullscan_steps <= 3);
    assert!(page_work.vm_steps < 1_000);
    println!(
        "v2_c06_plans source-dictionary first={first_page_plan} work={first_page_work:?} page={page_plan} work={page_work:?}"
    );

    // Time boundary access path.
    let latest_params = std::slice::from_ref(&watermark_i);
    let latest_plan = explain_plan(&connection, super::LATEST_TIME_SQL, latest_params);
    assert_indexed_plan(&latest_plan, super::BY_TIME_INDEX_NAME);
    let (latest_rows, latest_work) = run_work(&connection, super::LATEST_TIME_SQL, latest_params);
    assert_eq!(latest_rows.len(), 1);
    assert_eq!(latest_rows[0][0], Value::Integer(2_100_014));
    assert_bounded_work(latest_work, 1, 500);
    println!("v2_c06_plans time plan={latest_plan} work={latest_work:?}");
    let empty_time_scratch = Scratch::new("plans-empty-time");
    let empty_time_db = empty_time_scratch.db("empty-time");
    let empty_time_connection = open_compact_database(&empty_time_db);
    super::install_indexes(&empty_time_connection).expect("install empty time indexes");
    assert_true_empty_table_plans(&empty_time_connection, watermark);

    // Populated and empty source-time pages.
    for (index_name, sql, params, expected_rows) in [
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_SQL,
            vec![source_a_i.clone(), watermark_i.clone(), limit_i.clone()],
            64usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_CURSOR_SQL,
            vec![
                source_a_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                Value::Text("plan-activity-00-0200".to_owned()),
                Value::Integer(0),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_SQL,
            vec![
                Value::Integer(source_absent),
                watermark_i.clone(),
                limit_i.clone(),
            ],
            0usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_BEFORE_TIME_SQL,
            vec![
                source_a_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_BEFORE_TIME_SQL,
            vec![
                Value::Integer(source_absent),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                limit_i.clone(),
            ],
            0usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_THROUGH_TIME_SQL,
            vec![
                source_a_i.clone(),
                watermark_i.clone(),
                Value::Integer(2_100_014),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::BY_SOURCE_TIME_INDEX_NAME,
            super::SOURCE_PAGE_THROUGH_TIME_SQL,
            vec![
                Value::Integer(source_absent),
                watermark_i.clone(),
                Value::Integer(2_100_014),
                limit_i.clone(),
            ],
            0usize,
        ),
    ] {
        let plan = explain_plan(&connection, sql, &params);
        assert_indexed_plan(&plan, index_name);
        let (rows, work) = run_work(&connection, sql, &params);
        assert_eq!(rows.len(), expected_rows);
        assert_bounded_work(work, 64, 20_000);
        println!(
            "v2_c06_plans source-time plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }

    // Populated and empty session-time pages.
    for (sql, params, expected) in [
        (
            super::SESSION_PAGE_SQL,
            vec![
                Value::Integer(session_key),
                watermark_i.clone(),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::SESSION_PAGE_CURSOR_SQL,
            vec![
                Value::Integer(session_key),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                Value::Text("plan-activity-00-0166".to_owned()),
                Value::Integer(0),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::SESSION_PAGE_SQL,
            vec![
                Value::Integer(session_key + 10_000),
                watermark_i.clone(),
                limit_i.clone(),
            ],
            0usize,
        ),
        (
            super::SESSION_PAGE_BEFORE_TIME_SQL,
            vec![
                Value::Integer(session_key),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::SESSION_PAGE_BEFORE_TIME_SQL,
            vec![
                Value::Integer(session_key + 10_000),
                watermark_i.clone(),
                Value::Integer(2_050_000),
                limit_i.clone(),
            ],
            0usize,
        ),
        (
            super::SESSION_PAGE_THROUGH_TIME_SQL,
            vec![
                Value::Integer(session_key),
                watermark_i.clone(),
                Value::Integer(2_100_014),
                limit_i.clone(),
            ],
            64usize,
        ),
        (
            super::SESSION_PAGE_THROUGH_TIME_SQL,
            vec![
                Value::Integer(session_key + 10_000),
                watermark_i.clone(),
                Value::Integer(2_100_014),
                limit_i.clone(),
            ],
            0usize,
        ),
    ] {
        let plan = explain_plan(&connection, sql, &params);
        assert_indexed_plan(&plan, super::BY_SESSION_INDEX_NAME);
        let (rows, work) = run_work(&connection, sql, &params);
        assert_eq!(rows.len(), expected);
        assert_bounded_work(work, 64, 20_000);
        println!(
            "v2_c06_plans session-time plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }

    // Sparse session facts populated and empty.
    for (kind_code, expected_rows) in [
        (crate::v2_kind::KIND_CODE_LIFECYCLE, 2usize),
        (crate::v2_kind::KIND_CODE_RELATIONSHIP, 1),
    ] {
        let params = vec![
            Value::Integer(session_key),
            watermark_i.clone(),
            Value::Integer(kind_code),
        ];
        let plan = explain_plan(&connection, super::SESSION_FACT_SQL, &params);
        assert_indexed_plan(&plan, super::SESSION_FACTS_INDEX_NAME);
        let (rows, work) = run_work(&connection, super::SESSION_FACT_SQL, &params);
        assert_eq!(rows.len(), expected_rows);
        assert_bounded_work(work, 2, 2_000);
        println!("v2_c06_plans facts plan={plan} work={work:?}");
    }
    let empty_facts = vec![
        Value::Integer(session_key + 10_000),
        watermark_i.clone(),
        Value::Integer(crate::v2_kind::KIND_CODE_LIFECYCLE),
    ];
    let plan = explain_plan(&connection, super::SESSION_FACT_SQL, &empty_facts);
    assert_indexed_plan(&plan, super::SESSION_FACTS_INDEX_NAME);
    let (rows, work) = run_work(&connection, super::SESSION_FACT_SQL, &empty_facts);
    assert!(rows.is_empty());
    assert_bounded_work(work, 2, 2_000);

    // Worker lifecycle populated and empty.
    for (session, expected_rows) in [(session_key, 1usize), (session_key + 10_000, 0)] {
        let params = vec![Value::Integer(session), watermark_i.clone()];
        let plan = explain_plan(&connection, super::WORKER_LIFECYCLE_SQL, &params);
        assert_indexed_plan(&plan, super::WORKER_LIFECYCLE_INDEX_NAME);
        let (rows, work) = run_work(&connection, super::WORKER_LIFECYCLE_SQL, &params);
        assert_eq!(rows.len(), expected_rows);
        assert_bounded_work(work, 1, 2_000);
        println!(
            "v2_c06_plans worker plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }

    // Source-gap sparse partial index populated and empty. The MAX query
    // always returns one row, zero when no gap record is visible.
    for (source, expected_value) in [(source_a, source_a), (source_b, source_b)] {
        let params = vec![Value::Integer(source), watermark_i.clone()];
        let plan = explain_plan(&connection, super::SOURCE_GAP_SQL, &params);
        assert_indexed_plan(&plan, super::SOURCE_GAP_INDEX_NAME);
        let (rows, work) = run_work(&connection, super::SOURCE_GAP_SQL, &params);
        assert_eq!(rows.len(), 1);
        let expected: i64 = if expected_value == source_a {
            watermark
        } else {
            0
        };
        assert_eq!(rows[0][0], Value::Integer(expected));
        assert_bounded_work(work, 1, 2_000);
        println!(
            "v2_c06_plans source-gap plan={plan} work={work:?} rows={:?}",
            rows[0][0]
        );
    }

    // Sparse projection pages populated and empty (source c has activities
    // only, so every partial kind projection is empty there).
    for (index_name, sql, source, expected_rows) in [
        (
            super::TRACE_INDEX_NAME,
            super::TRACE_PAGE_SQL,
            source_a,
            3usize,
        ),
        (
            super::TRACE_INDEX_NAME,
            super::TRACE_PAGE_SQL,
            source_b,
            1usize,
        ),
        (
            super::TRACE_INDEX_NAME,
            super::TRACE_PAGE_SQL,
            source_empty,
            0usize,
        ),
        (super::MCP_INDEX_NAME, super::MCP_PAGE_SQL, source_a, 1usize),
        (
            super::MCP_INDEX_NAME,
            super::MCP_PAGE_SQL,
            source_empty,
            0usize,
        ),
        (
            super::USAGE_INDEX_NAME,
            super::USAGE_PAGE_SQL,
            source_a,
            2usize,
        ),
        (
            super::USAGE_INDEX_NAME,
            super::USAGE_PAGE_SQL,
            source_b,
            1usize,
        ),
        (
            super::USAGE_INDEX_NAME,
            super::USAGE_PAGE_SQL,
            source_empty,
            0usize,
        ),
    ] {
        let params = if sql == super::USAGE_PAGE_SQL {
            vec![
                Value::Integer(source),
                watermark_i.clone(),
                Value::Integer(0),
                Value::Integer(3_000_000),
                limit_i.clone(),
            ]
        } else {
            vec![
                Value::Integer(source),
                watermark_i.clone(),
                Value::Integer(64),
            ]
        };
        let plan = explain_plan(&connection, sql, &params);
        assert_indexed_plan(&plan, index_name);
        let (rows, work) = run_work(&connection, sql, &params);
        assert_eq!(
            rows.len(),
            expected_rows,
            "projection rows for {index_name}"
        );
        assert_bounded_work(work, 64, 5_000);
        println!(
            "v2_c06_plans {index_name} plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }

    // Metric and trace lookup sparse partial accesses populated and empty.
    let series_i = Value::Text("series-1".to_owned());
    for (index_name, sql, params, expected_rows) in [
        (
            super::METRIC_POINTS_INDEX_NAME,
            super::METRIC_POINTS_SQL,
            vec![
                Value::Integer(source_a),
                series_i.clone(),
                watermark_i.clone(),
                Value::Integer(64),
            ],
            1usize,
        ),
        (
            super::METRIC_POINTS_INDEX_NAME,
            super::METRIC_POINTS_SQL,
            vec![
                Value::Integer(source_empty),
                series_i.clone(),
                watermark_i.clone(),
                Value::Integer(64),
            ],
            0usize,
        ),
        (
            super::METRIC_DESCRIPTOR_INDEX_NAME,
            super::METRIC_DESCRIPTOR_SQL,
            vec![
                Value::Integer(source_a),
                series_i.clone(),
                watermark_i.clone(),
            ],
            1usize,
        ),
        (
            super::METRIC_DESCRIPTOR_INDEX_NAME,
            super::METRIC_DESCRIPTOR_SQL,
            vec![
                Value::Integer(source_empty),
                series_i.clone(),
                watermark_i.clone(),
            ],
            0usize,
        ),
        (
            super::TRACE_LOOKUP_INDEX_NAME,
            super::TRACE_LOOKUP_SQL,
            vec![
                Value::Integer(source_a),
                Value::Text("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
            ],
            1usize,
        ),
        (
            super::TRACE_LOOKUP_INDEX_NAME,
            super::TRACE_LOOKUP_SQL,
            vec![
                Value::Integer(source_empty),
                Value::Text("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
            ],
            0usize,
        ),
    ] {
        let plan = explain_plan(&connection, sql, &params);
        assert_indexed_plan(&plan, index_name);
        let (rows, work) = run_work(&connection, sql, &params);
        assert_eq!(
            rows.len(),
            expected_rows,
            "projection rows for {index_name}"
        );
        assert_bounded_work(work, 64, 5_000);
        println!(
            "v2_c06_plans {index_name} plan={plan} work={work:?} rows={}",
            rows.len()
        );
    }

    // Negative control: removing a required index makes its positive plan
    // assertion fail (table scan/temp sort or another access path appears).
    let missing_control = Scratch::new("plans-missing");
    let control_db = missing_control.db("plans");
    let control = open_compact_database(&control_db);
    let control_watermark = populated_plan_fixture(&control);
    super::install_indexes(&control).expect("install compact indexes");
    control
        .execute_batch("DROP INDEX agenturm_observations_by_source_time;")
        .expect("drop index for negative control");
    let params = vec![
        Value::Integer(source_a),
        Value::Integer(control_watermark),
        Value::Integer(64),
    ];
    let degraded = explain_plan(&control, super::SOURCE_PAGE_SQL, &params);
    println!("v2_c06_plans negative-control degraded plan={degraded}");
    assert!(
        !degraded.contains(super::BY_SOURCE_TIME_INDEX_NAME) || degraded.contains("TEMP B-TREE"),
        "dropping the required index must change or degrade the plan:\n{degraded}"
    );
    let degraded_positive = degraded.contains(super::BY_SOURCE_TIME_INDEX_NAME)
        && !degraded.contains("TEMP B-TREE")
        && !degraded.contains("SCAN o");
    assert!(
        !degraded_positive,
        "control must not satisfy positive plan assertion:\n{degraded}"
    );
}

#[test]
fn v2_c06_composition() {
    let scratch = Scratch::new("composition");
    let db = scratch.db("composition");
    let connection = Connection::open(&db).expect("open composition database");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable WAL for composition fixture");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable foreign keys for composition fixture");
    v2_admission::create_schema(&connection).expect("create real C05 compact schema");
    v2_admission::validate_schema(&connection).expect("C05 schema validates before C06 install");
    assert!(matches!(
        super::validate_indexes(&connection),
        Err(IndexError::MissingIndex(_))
    ));

    let sources = ["fixture.compose-b", "fixture.compose-a"];
    let mut rows = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for index in 0..12usize {
            rows.push(SeedRow::activity(
                source,
                &format!("compose-activity-{source_index}-{index:02}"),
                Some(&format!("compose-session-{source_index}")),
                5_000_000 + index as u64,
            ));
        }
        rows.push(SeedRow::lifecycle(
            source,
            &format!("compose-life-{source_index}"),
            &format!("compose-session-{source_index}"),
            5_100_000 + source_index as u64,
            None,
            None,
        ));
        rows.push(SeedRow::diagnostic_gap(
            source,
            &format!("compose-gap-{source_index}"),
            5_100_100 + source_index as u64,
        ));
    }
    let watermark = seed_rows(&connection, &sources, &rows);
    super::install_indexes(&connection).expect("install C06 indexes on real C05 schema");
    super::validate_indexes(&connection).expect("C06 indexes validate on real schema");
    v2_admission::validate_schema(&connection).expect("C05 schema validates with C06 indexes");
    let before_pages = walk_pages(&connection, watermark, None, None, None, 7);
    let before_rows = before_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(before_rows.len(), 28);

    // Drift, interrupted partial install, resume and rebuild all remain valid
    // against the real C05 schema composition.
    connection
        .execute_batch(
            "DROP INDEX agenturm_session_facts_by_kind;
             CREATE INDEX agenturm_session_facts_by_kind
                 ON agenturm_observations (session_key);
             DROP INDEX agenturm_observations_by_time;
             DROP INDEX agenturm_usage_history_by_source_time;
             DROP INDEX agenturm_source_gaps;
             CREATE INDEX agenturm_source_gaps
                 ON agenturm_observations (history_sequence);",
        )
        .expect("simulate interrupted and drifted composition");
    assert!(matches!(
        super::validate_indexes(&connection),
        Err(IndexError::MissingIndex(_)) | Err(IndexError::DriftedIndex(_))
    ));
    let during_rows = walk_pages(&connection, watermark, None, None, None, 7)
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(during_rows, before_rows);
    super::install_indexes(&connection).expect("resume on real composition");
    super::validate_indexes(&connection).expect("resumed indexes validate");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after resume");
    let resumed_rows = walk_pages(&connection, watermark, None, None, None, 7)
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(resumed_rows, before_rows);
    super::rebuild_indexes(&connection).expect("rebuild on real composition");
    super::validate_indexes(&connection).expect("rebuilt indexes validate");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after rebuild");
    let rebuilt_rows = walk_pages(&connection, watermark, None, None, None, 7)
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(rebuilt_rows, before_rows);
    println!(
        "v2_c06_composition C05->C06 schema validated, resumed and rebuilt with {} rows",
        rebuilt_rows.len()
    );
}

#[test]
fn v2_c06_resume() {
    let scratch = Scratch::new("resume");
    let db = scratch.db("resume");
    let connection = open_compact_database(&db);
    let sources = ["fixture.resume-b", "fixture.resume-a"];
    let mut rows = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for index in 0..80usize {
            rows.push(SeedRow::activity(
                source,
                &format!("resume-{source_index}-{index:04}"),
                Some(&format!("resume-session-{source_index}")),
                3_000_000 + index as u64,
            ));
        }
    }
    rows.push(SeedRow::diagnostic_gap(sources[1], "resume-gap", 3_000_100));
    let watermark = seed_rows(&connection, &sources, &rows);
    super::install_indexes(&connection).expect("initial index installation");
    super::validate_indexes(&connection).expect("initial validation");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after C06 install");
    let before_pages = walk_pages(&connection, watermark, None, None, None, 17);
    let before_rows = before_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    let schema_version_before: i64 = connection
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    let rootpages_before: BTreeMap<String, i64> = connection
        .prepare("SELECT name, rootpage FROM sqlite_schema WHERE type='index' AND name IN ('agenturm_observations_by_time', 'agenturm_observations_by_source_time', 'agenturm_observations_by_session', 'agenturm_session_facts_by_kind', 'agenturm_source_gaps')")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();

    // Simulate an interrupted/partial installation: some indexes missing and
    // one present with a drifted/partial definition.
    connection
        .execute_batch(
            "DROP INDEX agenturm_session_facts_by_kind;
             DROP INDEX agenturm_trace_observations_by_source_time;
             DROP INDEX agenturm_usage_history_by_source_time;
             DROP INDEX agenturm_observations_by_source_time;
             CREATE INDEX agenturm_observations_by_source_time
                 ON agenturm_observations (source_key);",
        )
        .unwrap();
    assert!(matches!(
        super::validate_indexes(&connection),
        Err(IndexError::MissingIndex(_)) | Err(IndexError::DriftedIndex(_))
    ));
    // Reads remain correct and do not fail while the index set is incomplete.
    let during_pages = walk_pages(&connection, watermark, None, None, None, 17);
    let during_rows = during_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(during_rows, before_rows);

    // One atomic resume repairs missing and drifted definitions from existing
    // rows without touching row data.
    super::install_indexes(&connection).expect("resume index installation");
    super::validate_indexes(&connection).expect("validated after resume");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after resume");
    let after_pages = walk_pages(&connection, watermark, None, None, None, 17);
    let after_rows = after_pages
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(after_rows, before_rows);
    let row_count: i64 = connection
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(row_count, 161);
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");

    // Idempotent no-op resume must not run DDL or rebuild valid indexes.
    let rootpages_after: BTreeMap<String, i64> = connection
        .prepare("SELECT name, rootpage FROM sqlite_schema WHERE type='index' AND name IN ('agenturm_observations_by_time', 'agenturm_observations_by_source_time', 'agenturm_observations_by_session', 'agenturm_session_facts_by_kind', 'agenturm_source_gaps')")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for name in [
        "agenturm_observations_by_time",
        "agenturm_observations_by_session",
        "agenturm_source_gaps",
    ] {
        assert_eq!(
            rootpages_after.get(name),
            rootpages_before.get(name),
            "untouched valid index {name} must not be rebuilt"
        );
    }
    let schema_version_after_resume: i64 = connection
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    super::install_indexes(&connection).expect("idempotent second install");
    let schema_version_after_idempotent: i64 = connection
        .pragma_query_value(None, "schema_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema_version_after_idempotent, schema_version_after_resume);
    assert_ne!(schema_version_after_idempotent, schema_version_before);

    // Atomic failure/rollback control: missing earlier indexes and a
    // conflicting table with the last index name make installation fail; the
    // earlier DDL from the same attempt must roll back completely.
    connection
        .execute_batch(
            "DROP INDEX agenturm_observations_by_time;
             DROP INDEX agenturm_session_facts_by_kind;
             DROP INDEX agenturm_usage_history_by_source_time;
             CREATE TABLE agenturm_usage_history_by_source_time (value INTEGER);",
        )
        .unwrap();
    let before_failed_resume: Vec<(String, String)> = connection
        .prepare("SELECT type, name FROM sqlite_schema WHERE type='index' AND name IN ('agenturm_observations_by_time', 'agenturm_observations_by_source_time', 'agenturm_session_facts_by_kind', 'agenturm_usage_history_by_source_time') ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(super::install_indexes(&connection).is_err());
    let after_failed_resume: Vec<(String, String)> = connection
        .prepare("SELECT type, name FROM sqlite_schema WHERE type='index' AND name IN ('agenturm_observations_by_time', 'agenturm_observations_by_source_time', 'agenturm_session_facts_by_kind', 'agenturm_usage_history_by_source_time') ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        after_failed_resume, before_failed_resume,
        "failed index installation must roll back all DDL atomically"
    );
    assert!(
        !after_failed_resume
            .iter()
            .any(|(_, name)| name == "agenturm_observations_by_time")
    );
    connection
        .execute_batch("DROP TABLE agenturm_usage_history_by_source_time;")
        .unwrap();
    super::install_indexes(&connection).expect("resume after conflict cleanup");
    super::validate_indexes(&connection).expect("validated after conflict resume");

    // Rebuild is atomic/idempotent too and preserves exact rows.
    super::rebuild_indexes(&connection).expect("atomic rebuild");
    super::validate_indexes(&connection).expect("validated after rebuild");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after rebuild");
    let rebuilt_rows = walk_pages(&connection, watermark, None, None, None, 17)
        .iter()
        .rev()
        .flat_map(|page| page.rows.iter().cloned())
        .collect::<Vec<_>>();
    assert_eq!(rebuilt_rows, before_rows);

    // A concurrent WAL reader is not blocked while an uncommitted index
    // installation transaction holds the writer connection.
    let writer = Connection::open(&db).expect("open writer connection");
    let reader = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open reader connection");
    writer
        .execute_batch("BEGIN IMMEDIATE; DROP INDEX agenturm_mcp_observations_by_source_time;")
        .expect("begin uncommitted index transaction");
    super::install_indexes(&writer).expect("install inside caller transaction");
    let reader_count: i64 = reader
        .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
            row.get(0)
        })
        .expect("reader must not be blocked by uncommitted DDL");
    assert_eq!(reader_count, 161);
    let reader_pages = walk_pages(&reader, watermark, None, None, None, 17);
    assert_eq!(reader_pages.len(), before_pages.len());
    writer
        .execute_batch("ROLLBACK;")
        .expect("rollback uncommitted index transaction");
    super::validate_indexes(&connection).expect("indexes intact after rollback");
    v2_admission::validate_schema(&connection).expect("C05 schema validates after rollback");
}

fn seed_measurement_rows(connection: &Connection) -> i64 {
    let sources = [
        "fixture.measure-source-alpha",
        "fixture.measure-source-beta",
        "fixture.measure-source-gamma",
    ];
    let session_padding = "m".repeat(96);
    let mut rows = Vec::new();
    for (source_index, source) in sources.iter().enumerate() {
        for index in 0..170usize {
            let session = if index % 19 == 0 {
                None
            } else {
                Some(format!(
                    "measure-session-{source_index}-{}-{session_padding}",
                    index % 12
                ))
            };
            let timestamp = 4_000_000u64 + (index as u64) * 5 + source_index as u64;
            let mut row = SeedRow::activity(
                source,
                &format!("measure-event-{source_index}-{index:04}-{}", "e".repeat(16)),
                session.as_deref(),
                timestamp,
            );
            if index % 17 == 0 {
                row = row.kind(
                    r#"{"kind":"lifecycle","state":"running","reason_code":null}"#,
                    crate::v2_kind::KIND_CODE_LIFECYCLE,
                    Some(crate::v2_kind::STATE_CODE_RUNNING),
                );
            } else if index % 23 == 0 {
                row = row.kind(
                    r#"{"kind":"relationship","relationship_kind":"spawned","parent_session_id":"parent"}"#,
                    crate::v2_kind::KIND_CODE_RELATIONSHIP,
                    None,
                );
            } else if index % 29 == 0 {
                row = row.kind(
                    r#"{"kind":"usage","input_tokens":1}"#,
                    crate::v2_kind::KIND_CODE_USAGE,
                    None,
                );
            } else if index % 31 == 0 {
                row = row.kind(
                    r#"{"kind":"span_token_usage","input_tokens":1}"#,
                    crate::v2_kind::KIND_CODE_SPAN_TOKEN_USAGE,
                    None,
                );
            } else if index % 37 == 0 {
                row = row.kind(
                    r#"{"kind":"trace_span"}"#,
                    crate::v2_kind::KIND_CODE_TRACE_SPAN,
                    None,
                );
            } else if index % 41 == 0 {
                row = row.kind(
                    r#"{"kind":"trace_progress"}"#,
                    crate::v2_kind::KIND_CODE_TRACE_PROGRESS,
                    None,
                );
            } else if index % 43 == 0 {
                row = row.kind(
                    r#"{"kind":"mcp_call"}"#,
                    crate::v2_kind::KIND_CODE_MCP_CALL,
                    None,
                );
            } else if index % 47 == 0 {
                row = row.kind(
                    r#"{"kind":"metric_descriptor","series_id":"series-1","description":"fixture"}"#,
                    crate::v2_kind::KIND_CODE_METRIC_DESCRIPTOR,
                    None,
                );
            } else if index % 53 == 0 {
                row = row.kind(
                    r#"{"kind":"metric_point","series":{"id":"series-1"}}"#,
                    crate::v2_kind::KIND_CODE_METRIC_POINT,
                    None,
                );
            }
            rows.push(row);
        }
        rows.push(SeedRow::lifecycle(
            source,
            &format!("measure-worker-{source_index}"),
            &format!("measure-session-{source_index}-0-{session_padding}"),
            4_099_000 + source_index as u64,
            Some("measure-worker"),
            Some("measure-turn"),
        ));
        rows.push(SeedRow::diagnostic_gap(
            source,
            &format!("measure-gap-{source_index}"),
            4_099_100 + source_index as u64,
        ));
    }
    seed_rows(connection, &sources, &rows)
}

fn write_wide_baseline(db: &Path, rows: &[SeedRow], source_order: &[&str]) {
    // Use the public Store schema creation (wide V1 tables/indexes), then
    // insert equivalent synthetic rows directly into the wide observation
    // table so index sizes compare the same logical dataset.
    let store = crate::Store::open(db).expect("create baseline wide store");
    drop(store);
    let connection = Connection::open(db).expect("open baseline wide database");
    connection
        .pragma_update(None, "foreign_keys", "OFF")
        .expect("baseline fixture insert skips foreign key checks");
    let _ = source_order;
    let transaction = connection
        .unchecked_transaction()
        .expect("begin baseline seed transaction");
    let batch_id = NEXT_BATCH.fetch_add(1, Ordering::Relaxed);
    let request_id = format!("c06-baseline-{batch_id}");
    let source_id = rows[0].source.as_str();
    transaction
        .execute(
            "INSERT INTO agenturm_ingest_receipts
                (request_id, source_id, batch_digest, event_count)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                request_id,
                source_id,
                "00".repeat(32),
                i64::try_from(rows.len()).unwrap()
            ],
        )
        .unwrap();
    transaction
        .execute(
            "INSERT INTO agenturm_history_batches
                (sequence, request_id, admitted_at_unix_ns)
             VALUES (?1, ?2, 0)",
            params![1i64, request_id],
        )
        .unwrap();
    let mut insert = transaction
        .prepare(
            "INSERT INTO agenturm_observations
                (source_id, event_id, revision, request_id, event_digest, scope,
                 session_id, worker_id, turn_id, operation_id,
                 observed_at_unix_ns, kind_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )
        .unwrap();
    for row in rows {
        let scope = if row.session.is_some() {
            "session"
        } else {
            "source"
        };
        insert
            .execute(params![
                row.source,
                row.event_id,
                i64::from(row.revision),
                request_id,
                "00".repeat(32),
                scope,
                row.session,
                row.worker,
                row.turn,
                row.operation,
                i64::try_from(row.observed_at_unix_ns).unwrap(),
                row.kind_json,
            ])
            .unwrap();
    }
    drop(insert);
    transaction.commit().unwrap();
}

#[test]
fn v2_c06_sizes() {
    let scratch = Scratch::new("sizes");
    let compact_path = scratch.db("compact");
    let compact = open_compact_database(&compact_path);
    let sources = [
        "fixture.measure-source-alpha",
        "fixture.measure-source-beta",
        "fixture.measure-source-gamma",
    ];
    let watermark = seed_measurement_rows(&compact);
    assert_eq!(watermark, 1);
    super::install_indexes(&compact).expect("install compact indexes for measurement");
    super::validate_indexes(&compact).expect("validate compact indexes");

    // Recover the same logical rows from the compact fixture for the wide
    // baseline without using any provider fixture or operator data.
    let rows: Vec<SeedRow> = compact
        .prepare(
            "SELECT s.source_id, o.event_id, o.revision, o.session_key, o.worker_id,
                    o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json,
                    o.kind_code, o.state_code, ss.session_id
             FROM agenturm_observations AS o
             JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
             LEFT JOIN agenturm_v2_session_keys AS ss
               ON ss.session_key = o.session_key AND ss.source_key = o.source_key
             ORDER BY o.observed_at_unix_ns, o.event_id, o.revision",
        )
        .unwrap()
        .query_map([], |row| {
            let source_bytes: Vec<u8> = row.get(0)?;
            let session_bytes: Option<Vec<u8>> = row.get(11)?;
            Ok(SeedRow {
                source: String::from_utf8(source_bytes).unwrap(),
                event_id: row.get(1)?,
                revision: u32::try_from(row.get::<_, i64>(2)?).unwrap(),
                observed_at_unix_ns: u64::try_from(row.get::<_, i64>(7)?).unwrap(),
                session: session_bytes.map(|bytes| String::from_utf8(bytes).unwrap()),
                worker: row.get(4)?,
                turn: row.get(5)?,
                operation: row.get(6)?,
                kind_json: row.get(8)?,
                kind_code: row.get(9)?,
                state_code: row.get(10)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let wide_path = scratch.db("wide");
    write_wide_baseline(&wide_path, &rows, &sources);
    let wide = Connection::open(&wide_path).expect("open wide baseline measurement reader");

    let compact_measurement =
        super::measure_index_storage(&compact).expect("measure compact indexes");
    let wide_measurement =
        super::measure_observation_storage(&wide).expect("measure wide baseline indexes");
    println!(
        "v2_c06_sizes compact page_size={} page_count={} free_pages={} table={} B secondary_indexes={} B all_indexes={} B dbstat_total={} B",
        compact_measurement.page_size,
        compact_measurement.page_count,
        compact_measurement.free_pages,
        compact_measurement.observation_table_bytes,
        compact_measurement.secondary_index_bytes,
        compact_measurement.all_index_bytes,
        compact_measurement.dbstat_total_bytes,
    );
    for (name, bytes) in &compact_measurement.index_bytes {
        println!("v2_c06_sizes compact index {name}={bytes} B");
    }
    println!(
        "v2_c06_sizes wide page_size={} page_count={} free_pages={} table={} B secondary_indexes={} B all_indexes={} B dbstat_total={} B",
        wide_measurement.page_size,
        wide_measurement.page_count,
        wide_measurement.free_pages,
        wide_measurement.observation_table_bytes,
        wide_measurement.secondary_index_bytes,
        wide_measurement.all_index_bytes,
        wide_measurement.dbstat_total_bytes,
    );
    for (name, bytes) in &wide_measurement.index_bytes {
        println!("v2_c06_sizes wide index {name}={bytes} B");
    }
    println!(
        "v2_c06_sizes rows={} compact_per_secondary_row={:.2} wide_per_secondary_row={:.2} compact_all_index_ratio={:.3}",
        rows.len(),
        compact_measurement.secondary_index_bytes as f64 / rows.len() as f64,
        wide_measurement.secondary_index_bytes as f64 / rows.len() as f64,
        compact_measurement.all_index_bytes as f64 / wide_measurement.all_index_bytes as f64,
    );

    // A02-style accounting checks: measured attribution is bounded by SQLite
    // allocation and matches direct dbstat sums for every named index.
    let allocated = compact_measurement.page_count * compact_measurement.page_size;
    assert!(compact_measurement.dbstat_total_bytes <= allocated);
    assert!(
        compact_measurement.observation_table_bytes + compact_measurement.all_index_bytes
            <= compact_measurement.dbstat_total_bytes
    );
    let mut direct_total = 0i64;
    for name in super::INDEX_NAMES {
        let bytes = compact_measurement
            .index_bytes
            .get(*name)
            .copied()
            .unwrap_or_else(|| panic!("missing measured compact index {name}"));
        assert!(bytes > 0, "populated index {name} must have measured pages");
        let direct: i64 = compact
            .query_row(
                "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bytes as i64, direct, "index {name} page attribution");
        direct_total += direct;
    }
    assert_eq!(
        direct_total as u64,
        compact_measurement.secondary_index_bytes
    );
    assert!(compact_measurement.all_index_bytes >= compact_measurement.secondary_index_bytes);
    assert!(
        compact_measurement.all_index_bytes < wide_measurement.all_index_bytes,
        "compact observation indexes ({} B) must be below wide baseline ({} B)",
        compact_measurement.all_index_bytes,
        wide_measurement.all_index_bytes
    );
    assert!(
        compact_measurement.secondary_index_bytes < wide_measurement.secondary_index_bytes,
        "compact secondary index bytes must be below wide baseline"
    );

    // Positive measurement control: a deliberately wide expression index on
    // the same rows is measured as growth and then removed.
    compact
        .execute_batch(
            "CREATE INDEX c06_wide_control ON agenturm_observations(observed_at_unix_ns, kind_json, event_id);",
        )
        .unwrap();
    let widened = super::measure_observation_storage(&compact).unwrap();
    let control_bytes = *widened
        .index_bytes
        .get("c06_wide_control")
        .expect("control index measured");
    assert!(control_bytes > 0);
    assert!(widened.all_index_bytes > compact_measurement.all_index_bytes);
    compact
        .execute_batch("DROP INDEX c06_wide_control;")
        .unwrap();

    // Negative schema controls: missing and drifted definitions fail closed.
    compact
        .execute_batch(
            "DROP INDEX agenturm_source_gaps;
             CREATE INDEX agenturm_source_gaps ON agenturm_observations(history_sequence);",
        )
        .unwrap();
    assert!(matches!(
        super::validate_indexes(&compact),
        Err(IndexError::DriftedIndex("agenturm_source_gaps"))
    ));
    assert!(matches!(
        super::measure_index_storage(&compact),
        Err(IndexError::DriftedIndex("agenturm_source_gaps"))
    ));
    compact
        .execute_batch("DROP INDEX agenturm_source_gaps;")
        .unwrap();
    assert!(matches!(
        super::validate_indexes(&compact),
        Err(IndexError::MissingIndex("agenturm_source_gaps"))
    ));

    // Empty fixture control: empty has smaller measured index bytes than the
    // populated fixture, and no row content is required for accounting.
    let empty_path = scratch.db("empty");
    let empty = open_compact_database(&empty_path);
    super::install_indexes(&empty).expect("install empty indexes");
    let empty_measurement = super::measure_index_storage(&empty).unwrap();
    println!(
        "v2_c06_sizes empty page_count={} table={} B secondary_indexes={} B all_indexes={} B dbstat_total={} B",
        empty_measurement.page_count,
        empty_measurement.observation_table_bytes,
        empty_measurement.secondary_index_bytes,
        empty_measurement.all_index_bytes,
        empty_measurement.dbstat_total_bytes,
    );
    assert!(empty_measurement.secondary_index_bytes < compact_measurement.secondary_index_bytes);
    assert!(empty_measurement.observation_table_bytes <= empty_measurement.page_size);
    for name in super::INDEX_NAMES {
        assert!(
            empty_measurement.index_bytes.contains_key(*name),
            "empty fixture still identifies {name}"
        );
    }
}
