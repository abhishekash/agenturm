//! Core compact history reader contract, page-size parity and adversarial
//! controls for C07. Synthetic temporary fixtures only.

use super::{
    CoreOptions, CursorFilter, HistoryReadWork, MAX_KIND_JSON_BYTES, SourceStream,
    build_stream_query, query_core, query_host_history, query_observations,
    query_observations_from_sources, query_turn_observations, query_worker_observations,
    query_worker_turn_observations,
};
use crate::v2_admission;
use crate::v2_indexes;
use crate::v2_receipts::AdmissionOutcome;
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind as StoredKind, Store,
    StoreError, StoredObservation, StoredScope,
};
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::{
    ExtensionId, HostSample, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, McpMethod, ObservationKind,
    ObservationPage, ObservationPosition, ObservationQuery, ReadSnapshot, RelationshipKind,
};
use rusqlite::types::Value;
use rusqlite::{Connection, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const ALPHA: &str = "fixture.c07-alpha";
const BETA: &str = "fixture.c07-beta";
const GAMMA: &str = "fixture.c07-gamma";
const HOST: &str = "host.c07-fixture";
const TIE_TIME: u64 = 5_000_000;

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let base = Path::new("/tmp/opencode/agenturm-v2-c07-tests");
        fs::create_dir_all(base).expect("create synthetic temporary root");
        let root = base.join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir(&root).expect("create isolated synthetic scratch");
        Self { root }
    }

    fn v1_db(&self) -> PathBuf {
        self.root.join("v1.sqlite")
    }

    fn compact_db(&self) -> PathBuf {
        self.root.join("compact.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_compact(db: &Path) -> Connection {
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
    v2_indexes::install_indexes(&connection).expect("install real C06 compact indexes");
    v2_indexes::validate_indexes(&connection).expect("validate real C06 compact indexes");
    v2_admission::validate_schema(&connection).expect("C05 schema validates with C06 indexes");
    connection
}

struct PairFixture {
    v1: Store,
    compact: Connection,
    next_request: u64,
    cursors: BTreeMap<String, String>,
    _scratch: Scratch,
}

impl PairFixture {
    fn open(label: &str) -> Self {
        let scratch = Scratch::new(label);
        let v1 = Store::open(scratch.v1_db()).expect("open v1 oracle store");
        let compact = open_compact(&scratch.compact_db());
        Self {
            v1,
            compact,
            next_request: 0,
            cursors: BTreeMap::new(),
            _scratch: scratch,
        }
    }

    fn commit_source(
        &mut self,
        source: &str,
        observations: Vec<StoredObservation>,
    ) -> (i64, usize) {
        self.next_request += 1;
        let sequence = self.next_request;
        let expected_cursor = self.cursors.get(source).cloned();
        let next_cursor = format!("c07-cursor-{sequence}");
        let batch = ObservationBatch {
            request_id: format!("c07-request-{sequence}"),
            source_id: source.to_owned(),
            expected_cursor,
            next_cursor: next_cursor.clone(),
            observations,
        };
        let v1_outcome = self
            .v1
            .commit_batch(&batch)
            .expect("v1 oracle commits valid batch");
        let compact_outcome = v2_admission::admit_compact_batch(&mut self.compact, &batch)
            .expect("compact admission commits valid batch");
        self.cursors.insert(source.to_owned(), next_cursor);
        match (v1_outcome, compact_outcome) {
            (
                CommitOutcome::Committed {
                    inserted: v1_inserted,
                },
                AdmissionOutcome::Committed {
                    sequence,
                    inserted: compact_inserted,
                },
            ) => {
                assert_eq!(v1_inserted, compact_inserted, "admission parity");
                (sequence.get(), compact_inserted)
            }
            (CommitOutcome::Replay, AdmissionOutcome::Replay { sequence }) => (sequence.get(), 0),
            (left, right) => panic!("commit outcome mismatch: {left:?} vs {right:?}"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stored_row(
    event_id: &str,
    revision: u32,
    session: Option<&str>,
    worker: Option<&str>,
    turn: Option<&str>,
    operation: Option<&str>,
    observed_at: u64,
    kind: StoredKind,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: if session.is_some() {
                StoredScope::Session
            } else {
                StoredScope::Source
            },
            session_id: session.map(str::to_owned),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: operation.map(str::to_owned),
        },
        observed_at_unix_ns: observed_at,
        kind,
    }
}

fn activity(event_id: &str, session: &str, at: u64) -> StoredObservation {
    stored_row(
        event_id,
        0,
        Some(session),
        None,
        None,
        None,
        at,
        StoredKind::Activity {
            category: "work".into(),
        },
    )
}

fn activity_with(
    event_id: &str,
    revision: u32,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    at: u64,
    category: &str,
) -> StoredObservation {
    stored_row(
        event_id,
        revision,
        Some(session),
        worker,
        turn,
        None,
        at,
        StoredKind::Activity {
            category: category.into(),
        },
    )
}

fn query_with_vm_steps(
    connection: &Connection,
    query: &ObservationQuery,
) -> (ObservationPage, HistoryReadWork, u64) {
    let steps = Arc::new(AtomicU64::new(0));
    let callback_steps = Arc::clone(&steps);
    connection.progress_handler(
        1,
        Some(move || {
            callback_steps.fetch_add(1, Ordering::Relaxed);
            false
        }),
    );
    let result = query_core(connection, query, CoreOptions::default(), None);
    connection.progress_handler(0, None::<fn() -> bool>);
    let (page, work) = result.expect("read C07 page while counting SQLite VM steps");
    (page, work, steps.load(Ordering::Relaxed))
}

fn configure_narrow_session_index_for_test(connection: &Connection) {
    connection
        .execute_batch(
            "DROP INDEX agenturm_observations_by_session;
             CREATE INDEX agenturm_observations_by_session
                 ON agenturm_observations (session_key, observed_at_unix_ns);",
        )
        .expect("install diagnostic narrow session index");
}

fn host_row(event_id: &str, at: u64) -> StoredObservation {
    stored_row(
        event_id,
        0,
        None,
        None,
        None,
        None,
        at,
        StoredKind::HostSample(HostSample {
            boot_id: "12345678-1234-1234-1234-123456789abc".into(),
            hostname: Some("fixture-host".into()),
            platform: None,
            clock_ticks_per_second: Some(100),
            cpu: None,
            load_1m_milli: Some(0),
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: Some(1024),
            memory_available_bytes: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: Vec::new(),
            processes_partial: false,
        }),
    )
}

fn source_rows(label: &str, source_index: usize, base: u64) -> Vec<StoredObservation> {
    let mut rows = Vec::new();
    for i in 0..6usize {
        let session = match i % 3 {
            0 => "session-shared",
            1 => "session-worker",
            _ => "session-corr",
        };
        let (worker, turn, operation) = match i % 6 {
            0 => (None, None, None),
            1 => (Some("worker-a"), Some("turn-a"), None),
            2 => (Some("worker-b"), Some("turn-a"), None),
            3 => (Some("worker-a"), Some("turn-b"), Some("op-act")),
            4 => (None, Some("turn-b"), None),
            _ => (Some("worker-b"), Some("turn-b"), None),
        };
        rows.push(stored_row(
            &format!("{label}-act-{i:02}"),
            0,
            Some(session),
            worker,
            turn,
            operation,
            base + ((i as u64) / 2) * 100,
            StoredKind::Activity {
                category: format!("cat-{i}"),
            },
        ));
    }
    let states = ["running", "completed", "failed", "paused", "interrupted"];
    for (index, state) in states.iter().enumerate() {
        let (worker, turn) = match index {
            0 => (None, Some("turn-state")),
            1 => (Some("worker-a"), Some("turn-state")),
            2 => (Some("worker-b"), Some("turn-state")),
            3 => (None, None),
            _ => (Some("worker-a"), None),
        };
        rows.push(stored_row(
            &format!("{label}-life-{state}"),
            0,
            Some("session-shared"),
            worker,
            turn,
            None,
            base + (index as u64 + 1) * 100 + 50,
            StoredKind::Lifecycle {
                state: (*state).into(),
                reason_code: None,
            },
        ));
    }
    rows.push(stored_row(
        &format!("{label}-diag"),
        0,
        None,
        None,
        None,
        None,
        base + 700,
        StoredKind::Diagnostic {
            code: "possible_source_gap".into(),
            severity: "warning".into(),
        },
    ));
    rows.push(stored_row(
        &format!("{label}-rel"),
        0,
        Some("session-worker"),
        Some("worker-a"),
        None,
        None,
        base + 800,
        StoredKind::Relationship {
            relationship_kind: RelationshipKind::Delegated,
            parent_session_id: "parent-session".into(),
        },
    ));
    rows.push(stored_row(
        &format!("{label}-tool"),
        0,
        Some("session-worker"),
        Some("worker-a"),
        Some("turn-a"),
        Some("op-tool"),
        base + 900,
        StoredKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
            operation: None,
        },
    ));
    rows.push(stored_row(
        &format!("{label}-msg"),
        0,
        Some("session-shared"),
        None,
        Some("turn-shared"),
        None,
        base + 950,
        StoredKind::Message {
            role: "user".into(),
        },
    ));
    rows.push(stored_row(
        &format!("{label}-usage"),
        0,
        Some("session-shared"),
        None,
        None,
        None,
        base + 960,
        StoredKind::Usage {
            input_tokens: Some(3),
            output_tokens: Some(2),
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: Some(5),
        },
    ));
    rows.push(stored_row(
        &format!("{label}-started"),
        0,
        Some("session-shared"),
        None,
        None,
        None,
        base + 970,
        StoredKind::SessionStarted,
    ));
    rows.push(stored_row(
        &format!("{label}-edit"),
        0,
        Some("session-worker"),
        Some("worker-a"),
        Some("turn-a"),
        Some("op-edit"),
        base + 980,
        StoredKind::FileEdit(agenturm_kernel::FileEdit {
            added: 1,
            updated: 0,
            deleted: 0,
            moved: 0,
        }),
    ));
    rows.push(stored_row(
        &format!("{label}-spawn"),
        0,
        Some("session-worker"),
        Some("worker-a"),
        Some("turn-a"),
        Some("op-spawn"),
        base + 990,
        StoredKind::WorkerSpawn(agenturm_kernel::WorkerSpawn {
            child_worker_id: "child-worker".into(),
        }),
    ));
    rows.push(stored_row(
        &format!("{label}-launch"),
        0,
        Some("session-worker"),
        Some("worker-b"),
        Some("turn-a"),
        Some("op-launch"),
        base + 995,
        StoredKind::WorkerLaunch(agenturm_kernel::WorkerLaunch {
            child_worker_id: "launch-worker".into(),
        }),
    ));
    rows.push(stored_row(
        &format!("{label}-req"),
        0,
        Some("session-shared"),
        None,
        Some("turn-req"),
        None,
        base + 999,
        StoredKind::NativeRequest(NativeRequest {
            request_id: format!("{:064x}", source_index * 100 + 1),
            request_kind: NativeRequestKind::Approval,
            state: NativeRequestState::Requested,
        }),
    ));
    rows.push(stored_row(
        &format!("{label}-perm"),
        0,
        Some("session-shared"),
        None,
        Some("turn-perm"),
        None,
        base + 1000,
        StoredKind::PermissionDecision(PermissionDecision {
            request_id: None,
            decision: PermissionDecisionKind::Allowed,
            capability: "write_files".into(),
            target: "./generated/".into(),
            scope: PermissionScope::Session,
            origin: PermissionOrigin::User,
        }),
    ));
    rows.push(stored_row(
        &format!("{label}-credits"),
        0,
        Some("session-shared"),
        None,
        None,
        None,
        base + 1010,
        StoredKind::CreditUsage { nanocredits: 9 },
    ));
    rows.push(stored_row(
        &format!("{label}-check"),
        0,
        Some("session-shared"),
        None,
        Some("turn-shared"),
        None,
        base + 1020,
        StoredKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    ));
    rows.push(stored_row(
        &format!("{label}-mcp"),
        0,
        Some("session-worker"),
        Some("worker-a"),
        Some("turn-a"),
        Some("op-mcp"),
        base + 1030,
        StoredKind::McpCall {
            server: Some("fixture-server".into()),
            tool: Some("read_file".into()),
            method: McpMethod::ToolsCall,
            duration_ns: Some(5),
            result: "succeeded".into(),
        },
    ));
    rows
}

fn seed_main_fixture() -> PairFixture {
    let mut fixture = PairFixture::open("main");
    let base = 1_000_000u64;
    // Insert in reverse external order so internal source keys do not match
    // required external byte ordering.
    for (source_index, (label, source)) in [("gamma", GAMMA), ("beta", BETA), ("alpha", ALPHA)]
        .iter()
        .enumerate()
    {
        fixture.commit_source(source, source_rows(label, source_index, base));
    }
    fixture.commit_source(
        HOST,
        vec![
            host_row("host-sample-base", base + 123),
            host_row("host-sample-tie", TIE_TIME),
        ],
    );
    for source in [GAMMA, BETA, ALPHA] {
        fixture.commit_source(
            source,
            vec![
                activity_with("tie-1", 0, "session-shared", None, None, TIE_TIME, "tie"),
                activity_with("tie-2", 0, "session-shared", None, None, TIE_TIME, "tie"),
            ],
        );
    }
    for source in [GAMMA, BETA, ALPHA] {
        fixture.commit_source(
            source,
            vec![activity_with(
                "tie-1",
                1,
                "session-shared",
                None,
                None,
                TIE_TIME,
                "corrected",
            )],
        );
    }
    fixture
}

#[derive(Clone, Copy)]
enum HistoryRead<'a> {
    Observations {
        allowed: Option<&'a BTreeSet<ExtensionId>>,
    },
    Host {
        allowed: Option<&'a BTreeSet<ExtensionId>>,
    },
    Turn(&'a str),
    WorkerTurn(&'a str, Option<&'a str>),
    Worker(Option<&'a str>),
}

fn read_v1(
    store: &Store,
    query: &ObservationQuery,
    read: &HistoryRead<'_>,
) -> Result<ObservationPage, StoreError> {
    match read {
        HistoryRead::Observations {
            allowed: Some(allowed),
        } => store.query_observations_from_sources(query, allowed),
        HistoryRead::Observations { allowed: None } => store.query_observations(query),
        HistoryRead::Host { allowed } => store.query_host_history(query, *allowed),
        HistoryRead::Turn(turn_id) => store.query_turn_observations(query, turn_id),
        HistoryRead::WorkerTurn(turn_id, worker_id) => {
            store.query_worker_turn_observations(query, turn_id, *worker_id)
        }
        HistoryRead::Worker(worker_id) => store.query_worker_observations(query, *worker_id),
    }
}

fn read_v2(
    connection: &Connection,
    query: &ObservationQuery,
    read: &HistoryRead<'_>,
) -> Result<ObservationPage, StoreError> {
    match read {
        HistoryRead::Observations {
            allowed: Some(allowed),
        } => query_observations_from_sources(connection, query, allowed),
        HistoryRead::Observations { allowed: None } => query_observations(connection, query),
        HistoryRead::Host { allowed } => query_host_history(connection, query, *allowed),
        HistoryRead::Turn(turn_id) => query_turn_observations(connection, query, turn_id),
        HistoryRead::WorkerTurn(turn_id, worker_id) => {
            query_worker_turn_observations(connection, query, turn_id, *worker_id)
        }
        HistoryRead::Worker(worker_id) => query_worker_observations(connection, query, *worker_id),
    }
}

fn error_kind(error: &StoreError) -> &'static str {
    match error {
        StoreError::Invalid(_) => "invalid",
        StoreError::SnapshotReplaced => "snapshot_replaced",
        StoreError::ExpiredHistorySnapshot { .. } => "expired_history_snapshot",
        StoreError::RequestConflict => "request_conflict",
        StoreError::StaleCursor => "stale_cursor",
        StoreError::EventConflict { .. } => "event_conflict",
        StoreError::Sqlite(_) => "sqlite",
        StoreError::Serialization(_) => "serialization",
        _ => "other",
    }
}

const MAX_WALK_PAGES: usize = 10_000;

fn walk_compare(
    v1: &Store,
    compact: &Connection,
    base: &ObservationQuery,
    read: HistoryRead<'_>,
    limit: usize,
) -> Vec<ObservationPage> {
    let mut query = base.clone();
    query.limit = limit;
    let mut pages = Vec::new();
    for page_index in 0..MAX_WALK_PAGES {
        let left = read_v1(v1, &query, &read)
            .unwrap_or_else(|error| panic!("v1 page {page_index} failed: {error}"));
        let right = read_v2(compact, &query, &read)
            .unwrap_or_else(|error| panic!("v2 page {page_index} failed: {error}"));
        assert_eq!(
            right, left,
            "page {page_index} parity failed at limit {limit}"
        );
        let next = right.older_position();
        pages.push(right);
        match next {
            Some(position) => {
                query.snapshot_id = Some(position.snapshot_id);
                query.before = Some(position);
            }
            None => return pages,
        }
    }
    panic!("pagination exceeded bounded walk limit");
}

fn assert_error_parity(
    v1: &Store,
    compact: &Connection,
    query: &ObservationQuery,
    read: HistoryRead<'_>,
    label: &str,
) {
    let left = read_v1(v1, query, &read).expect_err("v1 must reject invalid query");
    let right = read_v2(compact, query, &read).expect_err("v2 must reject invalid query");
    assert_eq!(error_kind(&right), error_kind(&left), "{label}");
    assert_eq!(right.to_string(), left.to_string(), "{label}");
}

fn ordering_key(row: &agenturm_kernel::Observation) -> (u64, &[u8], &[u8], u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str().as_bytes(),
        row.event_id.as_bytes(),
        row.revision,
    )
}

#[test]
fn v2_c07_order() {
    let fixture = seed_main_fixture();
    let base = ObservationQuery::latest(1);
    let oracle = fixture
        .v1
        .query_observations(&ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS))
        .expect("v1 oracle full history");
    assert!(!oracle.observations.is_empty());
    let mut total_pages = 0usize;
    for limit in [1usize, 7, 64, MAX_DURABLE_SNAPSHOT_OBSERVATIONS] {
        let pages = walk_compare(
            &fixture.v1,
            &fixture.compact,
            &base,
            HistoryRead::Observations { allowed: None },
            limit,
        );
        total_pages += pages.len();
        let mut flattened = Vec::new();
        for page in pages.iter().rev() {
            let mut previous: Option<(u64, Vec<u8>, Vec<u8>, u32)> = None;
            for row in &page.observations {
                let key = (
                    row.observed_at_unix_ns,
                    row.harness_id.as_str().as_bytes().to_vec(),
                    row.event_id.as_bytes().to_vec(),
                    row.revision,
                );
                if let Some(previous) = &previous {
                    assert!(*previous <= key, "page rows must be chronological");
                }
                previous = Some(key.clone());
                flattened.push(row.clone());
            }
        }
        assert_eq!(
            flattened, oracle.observations,
            "concatenated pages at limit {limit} must equal oracle with ties"
        );
        let unique: BTreeSet<(String, String, u32)> = flattened
            .iter()
            .map(|row| {
                (
                    row.harness_id.as_str().to_owned(),
                    row.event_id.clone(),
                    row.revision,
                )
            })
            .collect();
        assert_eq!(unique.len(), flattened.len(), "no duplicate rows");
        for pair in flattened.windows(2) {
            assert!(
                ordering_key(&pair[0]) <= ordering_key(&pair[1]),
                "global row order must be chronological by exact keys"
            );
        }
        let tie_rows: Vec<_> = flattened
            .iter()
            .filter(|row| row.observed_at_unix_ns == TIE_TIME)
            .map(|row| {
                (
                    row.harness_id.as_str().to_owned(),
                    row.event_id.clone(),
                    row.revision,
                )
            })
            .collect();
        let expected_ties: Vec<(String, String, u32)> = [ALPHA, BETA, GAMMA]
            .into_iter()
            .flat_map(|source| {
                [
                    (source.to_owned(), "tie-1".to_owned(), 0),
                    (source.to_owned(), "tie-1".to_owned(), 1),
                    (source.to_owned(), "tie-2".to_owned(), 0),
                ]
            })
            .collect();
        assert_eq!(
            tie_rows, expected_ties,
            "equal timestamps order by external source, event ID and revision"
        );
    }
    println!(
        "v2_c07_order pages={total_pages} rows={} ties={}",
        oracle.observations.len(),
        oracle
            .observations
            .iter()
            .filter(|row| row.observed_at_unix_ns == TIE_TIME)
            .count()
    );
}

#[test]
fn v2_c07_worker() {
    let mut fixture = PairFixture::open("worker");
    let rows = vec![
        activity_with(
            "workerless-newest",
            0,
            "worker-session",
            None,
            Some("turn-1"),
            600,
            "main",
        ),
        activity_with(
            "worker-a-turn1",
            0,
            "worker-session",
            Some("worker-a"),
            Some("turn-1"),
            500,
            "a",
        ),
        activity_with(
            "worker-b-turn1",
            0,
            "worker-session",
            Some("worker-b"),
            Some("turn-1"),
            400,
            "b",
        ),
        activity_with(
            "workerless-old",
            0,
            "worker-session",
            None,
            Some("turn-2"),
            300,
            "main",
        ),
        activity_with(
            "worker-a-turn2",
            0,
            "worker-session",
            Some("worker-a"),
            Some("turn-2"),
            200,
            "a",
        ),
        activity_with(
            "workerless-no-turn",
            0,
            "worker-session",
            None,
            None,
            100,
            "main",
        ),
        activity_with(
            "worker-a-no-turn",
            0,
            "worker-session",
            Some("worker-a"),
            None,
            150,
            "a",
        ),
        stored_row(
            "worker-source-diag",
            0,
            None,
            None,
            None,
            None,
            700,
            StoredKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
        ),
    ];
    fixture.commit_source(ALPHA, rows);
    fixture.commit_source(
        BETA,
        vec![activity_with(
            "beta-worker-a",
            0,
            "worker-session",
            Some("worker-a"),
            Some("turn-1"),
            550,
            "beta-a",
        )],
    );

    let base = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("worker-session".into()),
        before: None,
        snapshot_id: None,
        limit: 1,
    };
    for (worker, expected_events) in [
        (
            None,
            vec!["workerless-newest", "workerless-old", "workerless-no-turn"],
        ),
        (
            Some("worker-a"),
            vec!["worker-a-turn1", "worker-a-turn2", "worker-a-no-turn"],
        ),
        (Some("worker-b"), vec!["worker-b-turn1"]),
    ] {
        for limit in [1usize, 7, 64] {
            let pages = walk_compare(
                &fixture.v1,
                &fixture.compact,
                &base,
                HistoryRead::Worker(worker),
                limit,
            );
            let mut rows: Vec<_> = pages
                .iter()
                .rev()
                .flat_map(|page| page.observations.iter().cloned())
                .collect();
            assert_eq!(rows.len(), expected_events.len());
            for row in &rows {
                assert_eq!(row.identity.worker_id.as_deref(), worker);
                match worker {
                    Some(worker) => assert_eq!(row.identity.worker_id.as_deref(), Some(worker)),
                    None => {
                        assert!(row.identity.worker_id.is_none());
                        assert!(row.identity.worker_id.as_deref().is_none());
                    }
                }
            }
            rows.sort_by_key(|row| row.event_id.clone());
            let mut expected = expected_events.clone();
            expected.sort();
            assert_eq!(
                rows.iter()
                    .map(|row| row.event_id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(
                rows.iter().all(|row| row.event_id != "worker-source-diag"),
                "source-scoped row must not enter session worker scope"
            );
        }
    }

    // Filtering must happen before the page limit: the newest row is
    // workerless, yet exact worker-a page 1 starts at worker-a's newest row.
    let first_worker_a = query_worker_observations(
        &fixture.compact,
        &ObservationQuery::latest(1),
        Some("worker-a"),
    );
    assert!(
        first_worker_a.is_err(),
        "worker query still requires source/session"
    );
    let first_worker_a = query_worker_observations(&fixture.compact, &base, Some("worker-a"))
        .expect("worker-a first page");
    assert_eq!(first_worker_a.observations.len(), 1);
    assert_eq!(first_worker_a.observations[0].event_id, "worker-a-turn1");
    assert!(first_worker_a.has_more);
    let first_workerless =
        query_worker_observations(&fixture.compact, &base, None).expect("workerless first page");
    assert_eq!(first_workerless.observations.len(), 1);
    assert_eq!(
        first_workerless.observations[0].event_id,
        "workerless-newest"
    );
    assert!(
        first_workerless.observations[0]
            .identity
            .worker_id
            .is_none()
    );
    assert!(first_workerless.has_more);

    // Exact turn scope spans all workers, while workerless turn never leaks.
    let turn_query = base.clone();
    for (worker, expected_exact) in [
        (None, vec!["workerless-newest"]),
        (Some("worker-a"), vec!["worker-a-turn1"]),
        (Some("worker-b"), vec!["worker-b-turn1"]),
    ] {
        let pages = walk_compare(
            &fixture.v1,
            &fixture.compact,
            &turn_query,
            HistoryRead::WorkerTurn("turn-1", worker),
            1,
        );
        let rows: Vec<_> = pages
            .iter()
            .rev()
            .flat_map(|page| page.observations.iter().cloned())
            .collect();
        assert_eq!(
            rows.iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            expected_exact
        );
        for row in &rows {
            assert_eq!(row.identity.worker_id.as_deref(), worker);
            assert_eq!(row.identity.turn_id.as_deref(), Some("turn-1"));
        }
    }
    let turn_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &turn_query,
        HistoryRead::Turn("turn-1"),
        1,
    );
    let turn_rows: Vec<_> = turn_pages
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter().cloned())
        .collect();
    assert_eq!(
        turn_rows
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["worker-b-turn1", "worker-a-turn1", "workerless-newest"]
    );
    assert_eq!(turn_rows.len(), 3);
    assert!(turn_rows.iter().any(|row| row.identity.worker_id.is_none()));
    assert!(
        turn_rows
            .iter()
            .any(|row| row.identity.worker_id.as_deref() == Some("worker-a"))
    );
    assert!(
        turn_rows
            .iter()
            .any(|row| row.identity.worker_id.as_deref() == Some("worker-b"))
    );

    // Same external session under another source remains a separate scope.
    let beta_base = ObservationQuery {
        harness_id: Some(BETA.into()),
        ..base.clone()
    };
    let beta_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &beta_base,
        HistoryRead::Worker(Some("worker-a")),
        1,
    );
    let beta_rows: Vec<_> = beta_pages
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter().cloned())
        .collect();
    assert_eq!(beta_rows.len(), 1);
    assert_eq!(beta_rows[0].event_id, "beta-worker-a");
    assert_eq!(beta_rows[0].harness_id.as_str(), BETA);
}

#[test]
fn v2_c07_cursor() {
    let mut fixture = PairFixture::open("cursor");
    fixture.commit_source(
        ALPHA,
        vec![
            activity("a1", "session", 100),
            activity("a2", "session", 200),
        ],
    );
    fixture.commit_source(
        BETA,
        vec![
            activity("b1", "session", 150),
            activity("b2", "session", 250),
        ],
    );
    let page = query_observations(&fixture.compact, &ObservationQuery::latest(1))
        .expect("first compact page");
    assert_eq!(page.observations.len(), 1);
    assert_eq!(page.observations[0].event_id, "b2");
    assert!(page.has_more);
    let snapshot = page.snapshot_id;
    let position = page.older_position().expect("first page has cursor");
    assert_eq!(position.snapshot_id, snapshot);
    let alpha_page = query_observations(
        &fixture.compact,
        &ObservationQuery {
            harness_id: Some(ALPHA.into()),
            ..ObservationQuery::latest(1)
        },
    )
    .expect("alpha scoped page");
    let alpha_position = alpha_page
        .older_position()
        .expect("alpha scoped page has cursor");
    assert_eq!(alpha_position.harness_id, ALPHA);
    assert_eq!(alpha_position.snapshot_id, snapshot);

    let continuation = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: Some(position.clone()),
        snapshot_id: Some(snapshot),
        limit: 1,
    };
    let older = query_observations(&fixture.compact, &continuation).expect("valid continuation");
    assert!(older.snapshot_id == snapshot);
    assert!(!older.observations.is_empty());

    // Future snapshot and mismatched cursor token are refused.
    let future = ReadSnapshot::new(snapshot.watermark() + 100, snapshot.incarnation());
    let future_query = ObservationQuery {
        snapshot_id: Some(future),
        ..ObservationQuery::latest(1)
    };
    assert!(matches!(
        query_observations(&fixture.compact, &future_query),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    let future_cursor = ObservationQuery {
        before: Some(ObservationPosition {
            snapshot_id: future,
            ..position.clone()
        }),
        snapshot_id: Some(future),
        limit: 1,
        harness_id: None,
        session_id: None,
    };
    assert!(matches!(
        query_observations(&fixture.compact, &future_cursor),
        Err(StoreError::Invalid("query snapshot ID is from the future"))
    ));
    let mut mismatched = continuation.clone();
    mismatched.snapshot_id = None;
    assert!(matches!(
        query_observations(&fixture.compact, &mismatched),
        Err(StoreError::Invalid("query cursor snapshot does not match"))
    ));
    let mut wrong_snapshot = continuation.clone();
    wrong_snapshot.before = Some(ObservationPosition {
        snapshot_id: ReadSnapshot::new(snapshot.watermark() + 1, snapshot.incarnation()),
        ..position.clone()
    });
    assert!(matches!(
        query_observations(&fixture.compact, &wrong_snapshot),
        Err(StoreError::Invalid("query cursor snapshot does not match"))
    ));

    // Wrong archive/incarnation token is refused before rows are read.
    let other_incarnation = "0123456789abcdef0123456789abcdef"
        .parse::<agenturm_kernel::ReadIncarnation>()
        .expect("valid incarnation");
    let wrong_archive = ReadSnapshot::new(snapshot.watermark(), Some(other_incarnation));
    let archive_query = ObservationQuery {
        snapshot_id: Some(wrong_archive),
        ..ObservationQuery::latest(1)
    };
    assert!(matches!(
        query_observations(&fixture.compact, &archive_query),
        Err(StoreError::SnapshotReplaced)
    ));
    let archive_cursor = ObservationQuery {
        before: Some(ObservationPosition {
            snapshot_id: wrong_archive,
            ..position.clone()
        }),
        snapshot_id: Some(wrong_archive),
        ..ObservationQuery::latest(1)
    };
    assert!(matches!(
        query_observations(&fixture.compact, &archive_cursor),
        Err(StoreError::SnapshotReplaced)
    ));

    // Wrong cursor source, malformed or oversized cursor bytes are refused.
    let scoped = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: None,
        before: Some(alpha_position.clone()),
        snapshot_id: Some(snapshot),
        limit: 1,
    };
    let wrong_source = ObservationQuery {
        before: Some(ObservationPosition {
            harness_id: BETA.into(),
            ..alpha_position.clone()
        }),
        ..scoped.clone()
    };
    assert!(matches!(
        query_observations(&fixture.compact, &wrong_source),
        Err(StoreError::Invalid("query cursor source does not match"))
    ));
    for (bad, message) in [
        (
            ObservationQuery {
                harness_id: None,
                before: Some(ObservationPosition {
                    harness_id: "a".repeat(97),
                    ..position.clone()
                }),
                ..continuation.clone()
            },
            "harness ID",
        ),
        (
            ObservationQuery {
                harness_id: None,
                before: Some(ObservationPosition {
                    harness_id: "bad source".into(),
                    ..position.clone()
                }),
                ..continuation.clone()
            },
            "harness ID",
        ),
        (
            ObservationQuery {
                harness_id: None,
                before: Some(ObservationPosition {
                    event_id: "e".repeat(257),
                    ..position.clone()
                }),
                ..continuation.clone()
            },
            "event ID",
        ),
        (
            ObservationQuery {
                harness_id: None,
                before: Some(ObservationPosition {
                    event_id: "bad event".into(),
                    ..position.clone()
                }),
                ..continuation.clone()
            },
            "event ID",
        ),
        (
            ObservationQuery {
                harness_id: None,
                before: Some(ObservationPosition {
                    observed_at_unix_ns: i64::MAX as u64 + 1,
                    ..position.clone()
                }),
                ..continuation.clone()
            },
            "query timestamp exceeds SQLite INTEGER",
        ),
    ] {
        let error =
            query_observations(&fixture.compact, &bad).expect_err("invalid cursor must be refused");
        assert!(
            matches!(error, StoreError::Invalid(actual) if actual == message),
            "expected {message:?}, got {error}"
        );
    }

    // Source/session/turn/worker byte and identifier limits validate before SQL.
    let mut base_scope = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("session".into()),
        before: None,
        snapshot_id: None,
        limit: 1,
    };
    base_scope.harness_id = Some("a".repeat(97));
    assert!(matches!(
        query_observations(&fixture.compact, &base_scope),
        Err(StoreError::Invalid("harness ID"))
    ));
    base_scope.harness_id = Some(ALPHA.into());
    base_scope.session_id = Some("s".repeat(513));
    assert!(matches!(
        query_observations(&fixture.compact, &base_scope),
        Err(StoreError::Invalid("session ID"))
    ));
    base_scope.session_id = Some("session".into());
    assert!(matches!(
        query_turn_observations(&fixture.compact, &base_scope, &"t".repeat(513)),
        Err(StoreError::Invalid("turn ID"))
    ));
    assert!(matches!(
        query_worker_turn_observations(
            &fixture.compact,
            &base_scope,
            "turn",
            Some(&"w".repeat(513))
        ),
        Err(StoreError::Invalid("worker ID"))
    ));
    assert!(matches!(
        query_worker_observations(&fixture.compact, &base_scope, Some(&"w".repeat(513))),
        Err(StoreError::Invalid("worker ID"))
    ));
    assert!(matches!(
        query_worker_observations(&fixture.compact, &ObservationQuery::latest(1), None),
        Err(StoreError::Invalid(
            "worker history requires a source and session"
        ))
    ));
    assert!(matches!(
        query_turn_observations(&fixture.compact, &ObservationQuery::latest(1), "turn"),
        Err(StoreError::Invalid(
            "turn history requires a source and session"
        ))
    ));

    // Stale cutoff: advancing retention expires the old snapshot and cursor.
    let head = snapshot.watermark() as i64;
    fixture
        .compact
        .execute(
            "UPDATE agenturm_retention_state
             SET snapshot_offset=?1, minimum_snapshot_id=?2 WHERE singleton=1",
            params![1_i64, head + 1],
        )
        .expect("simulate retention advance");
    fixture
        .compact
        .execute(
            "DELETE FROM agenturm_observations WHERE event_id = 'a1'",
            [],
        )
        .expect("simulate pruned row");
    let stale_error = query_observations(&fixture.compact, &continuation)
        .expect_err("stale snapshot cursor must be refused");
    assert!(
        matches!(
            stale_error,
            StoreError::ExpiredHistorySnapshot { minimum_snapshot_id }
                if minimum_snapshot_id == ReadSnapshot::new(head as u64 + 1, None)
        ),
        "unexpected stale cutoff error: {stale_error}"
    );
    let fresh = query_observations(&fixture.compact, &ObservationQuery::latest(10))
        .expect("fresh snapshot after retention advance");
    assert_eq!(fresh.snapshot_id, ReadSnapshot::new(head as u64 + 1, None));
    assert!(fresh.observations.iter().all(|row| row.event_id != "a1"));
    assert_eq!(fresh.observations.len(), 3);

    // Archive replacement invalidates the previous incarnation outright.
    fixture
        .compact
        .execute(
            "INSERT INTO agenturm_store_meta(key, value)
             VALUES ('read_incarnation', '0123456789abcdef0123456789abcdef')",
            [],
        )
        .expect("simulate restored archive incarnation");
    assert!(matches!(
        query_observations(
            &fixture.compact,
            &ObservationQuery {
                snapshot_id: Some(fresh.snapshot_id),
                ..ObservationQuery::latest(10)
            }
        ),
        Err(StoreError::SnapshotReplaced)
    ));
    let new_archive = query_observations(&fixture.compact, &ObservationQuery::latest(10))
        .expect("fresh archive snapshot");
    assert!(new_archive.snapshot_id.incarnation().is_some());
    assert_ne!(new_archive.snapshot_id, fresh.snapshot_id);
    assert!(matches!(
        query_observations(
            &fixture.compact,
            &ObservationQuery {
                snapshot_id: Some(ReadSnapshot::new(new_archive.snapshot_id.watermark(), None)),
                ..ObservationQuery::latest(10)
            }
        ),
        Err(StoreError::SnapshotReplaced)
    ));
    assert_eq!(
        query_observations(
            &fixture.compact,
            &ObservationQuery {
                snapshot_id: Some(new_archive.snapshot_id),
                ..ObservationQuery::latest(10)
            }
        )
        .expect("pinned fresh archive snapshot"),
        new_archive
    );
}

fn replay_compact_snapshot(
    connection: &Connection,
    base: &ObservationQuery,
    snapshot: ReadSnapshot,
    limit: usize,
) -> Vec<ObservationPage> {
    let mut query = base.clone();
    query.snapshot_id = Some(snapshot);
    query.limit = limit;
    let mut pages = Vec::new();
    for _ in 0..MAX_WALK_PAGES {
        let page = query_observations(connection, &query).expect("old snapshot page remains valid");
        assert_eq!(page.snapshot_id, snapshot);
        let next = page.older_position();
        pages.push(page);
        match next {
            Some(position) => {
                query.before = Some(position);
                query.snapshot_id = Some(snapshot);
            }
            None => return pages,
        }
    }
    panic!("old snapshot pagination did not terminate");
}

#[test]
fn v2_c07_append() {
    let mut fixture = PairFixture::open("append");
    fixture.commit_source(
        ALPHA,
        vec![
            activity("phase1-a1", "append-session", 1000),
            activity("phase1-a2", "append-session", 2000),
            activity("phase1-shared", "append-session", 1500),
        ],
    );
    fixture.commit_source(
        BETA,
        vec![
            activity("phase1-b1", "append-session", 1800),
            activity("phase1-b2", "append-session", 2100),
        ],
    );
    let base = ObservationQuery::latest(1);
    let page_limits = [1usize, 7, 64, MAX_DURABLE_SNAPSHOT_OBSERVATIONS];
    let old_pages_by_limit: Vec<Vec<ObservationPage>> = page_limits
        .iter()
        .map(|&limit| {
            walk_compare(
                &fixture.v1,
                &fixture.compact,
                &base,
                HistoryRead::Observations { allowed: None },
                limit,
            )
        })
        .collect();
    let old_page =
        query_observations(&fixture.compact, &ObservationQuery::latest(2)).expect("old first page");
    let old_snapshot = old_page.snapshot_id;
    let old_cursor = old_page.older_position().expect("old cursor");
    let old_all: Vec<_> = old_pages_by_limit[0]
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter().cloned())
        .collect();
    assert_eq!(old_all.len(), 5);
    assert!(
        old_all
            .iter()
            .all(|row| row.event_id.starts_with("phase1-"))
    );
    assert!(
        !old_all
            .iter()
            .any(|row| row.event_id == "phase1-a1" && row.revision == 1)
    );

    // Append newer rows, an older timestamp row and a correction between pages.
    fixture.commit_source(
        ALPHA,
        vec![
            activity_with(
                "phase1-a1",
                1,
                "append-session",
                None,
                None,
                1200,
                "corrected",
            ),
            activity("phase2-a3", "append-session", 3000),
            activity("phase2-old", "append-session", 500),
        ],
    );
    fixture.commit_source(BETA, vec![activity("phase2-b3", "append-session", 2200)]);
    fixture.commit_source(GAMMA, vec![activity("phase2-g1", "append-session", 2500)]);
    // Old snapshot first page and continuation remain byte-stable and pinned.
    assert_eq!(
        query_observations(
            &fixture.compact,
            &ObservationQuery {
                snapshot_id: Some(old_snapshot),
                ..ObservationQuery::latest(2)
            }
        )
        .expect("old first page after append"),
        old_page
    );
    let old_continuation = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: Some(old_cursor.clone()),
        snapshot_id: Some(old_snapshot),
        limit: 2,
    };
    let old_continuation_v1 = fixture
        .v1
        .query_observations(&old_continuation)
        .expect("v1 old continuation");
    let old_continuation_v2 =
        query_observations(&fixture.compact, &old_continuation).expect("v2 old continuation");
    assert_eq!(old_continuation_v2, old_continuation_v1);
    assert!(
        old_continuation_v2
            .observations
            .iter()
            .all(|row| row.event_id.starts_with("phase1-") && row.revision == 0)
    );
    for (&limit, old_pages) in page_limits.iter().zip(&old_pages_by_limit) {
        assert_eq!(
            &replay_compact_snapshot(&fixture.compact, &base, old_snapshot, limit),
            old_pages
        );
    }

    // Current snapshot sees append and correction, and remains V1-equivalent.
    let current_all: Vec<_> = {
        let mut all = Vec::new();
        for &limit in &page_limits {
            let current_pages = walk_compare(
                &fixture.v1,
                &fixture.compact,
                &base,
                HistoryRead::Observations { allowed: None },
                limit,
            );
            let flattened: Vec<_> = current_pages
                .iter()
                .rev()
                .flat_map(|page| page.observations.iter().cloned())
                .collect();
            if limit == 1 {
                all = flattened;
            }
        }
        all
    };
    assert!(current_all.iter().any(|row| row.event_id == "phase2-a3"));
    assert!(current_all.iter().any(|row| row.event_id == "phase2-old"));
    assert!(current_all.iter().any(|row| row.event_id == "phase2-b3"));
    assert!(current_all.iter().any(|row| row.event_id == "phase2-g1"));
    assert!(
        current_all
            .iter()
            .any(|row| row.event_id == "phase1-a1" && row.revision == 1)
    );
    assert!(
        current_all
            .iter()
            .any(|row| row.event_id == "phase1-a1" && row.revision == 0)
    );
    assert!(
        !old_all
            .iter()
            .any(|row| row.event_id.starts_with("phase2-"))
    );
}

#[test]
fn v2_c07_narrow_session_index_ties_and_pinned_newer_rows() {
    let mut fixture = PairFixture::open("narrow-session-index");
    let mut tied = Vec::with_capacity(4096);
    for index in 0..4094 {
        tied.push(activity(
            &format!("tie-{index:04}"),
            "narrow-session",
            TIE_TIME,
        ));
    }
    tied.push(activity_with(
        "tie-4094",
        0,
        "narrow-session",
        None,
        None,
        TIE_TIME,
        "revision-zero",
    ));
    tied.push(activity_with(
        "tie-4094",
        1,
        "narrow-session",
        None,
        None,
        TIE_TIME,
        "revision-one",
    ));
    assert_eq!(tied.len(), 4096);
    for batch in tied.chunks(1_000) {
        fixture.commit_source(ALPHA, batch.to_vec());
    }

    let old_first_query = ObservationQuery {
        harness_id: Some(ALPHA.to_owned()),
        session_id: Some("narrow-session".to_owned()),
        ..ObservationQuery::latest(2)
    };
    let old_first = fixture
        .v1
        .query_observations(&old_first_query)
        .expect("capture initial C07 snapshot");
    assert_eq!(old_first.observations.len(), 2);
    let snapshot_id = old_first.snapshot_id;
    let revision_one = ObservationQuery {
        limit: 1,
        ..old_first_query.clone()
    };
    let revision_one = fixture
        .v1
        .query_observations(&revision_one)
        .expect("read newest tied revision");
    assert_eq!(revision_one.observations[0].event_id, "tie-4094");
    assert_eq!(revision_one.observations[0].revision, 1);
    let revision_cursor = revision_one
        .older_position()
        .expect("revision cursor is available");
    let revision_zero_query = ObservationQuery {
        before: Some(revision_cursor.clone()),
        snapshot_id: Some(snapshot_id),
        limit: 1,
        ..old_first_query.clone()
    };
    let revision_zero = fixture
        .v1
        .query_observations(&revision_zero_query)
        .expect("read immediately older revision");
    assert_eq!(revision_zero.observations[0].event_id, "tie-4094");
    assert_eq!(revision_zero.observations[0].revision, 0);

    let all_ties = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &old_first_query,
        HistoryRead::Observations { allowed: None },
        257,
    );
    assert_eq!(
        all_ties
            .iter()
            .map(|page| page.observations.len())
            .sum::<usize>(),
        4096
    );

    let mut appended = Vec::with_capacity(4098);
    appended.push(activity_with(
        "tie-0000",
        1,
        "narrow-session",
        None,
        None,
        TIE_TIME,
        "corrected-after-snapshot",
    ));
    for index in 0..4097 {
        appended.push(activity(
            &format!("newer-{index:05}"),
            "narrow-session",
            TIE_TIME + 1,
        ));
    }
    for batch in appended.chunks(1_000) {
        fixture.commit_source(ALPHA, batch.to_vec());
    }

    let tie_query = ObservationQuery {
        before: Some(ObservationPosition {
            observed_at_unix_ns: TIE_TIME + 1,
            harness_id: ALPHA.to_owned(),
            event_id: "0".to_owned(),
            revision: 0,
            snapshot_id,
        }),
        snapshot_id: Some(snapshot_id),
        ..old_first_query.clone()
    };
    let pinned_query = ObservationQuery {
        snapshot_id: Some(snapshot_id),
        ..old_first_query.clone()
    };
    let (wide_tie_page, wide_tie_work, wide_tie_steps) =
        query_with_vm_steps(&fixture.compact, &tie_query);
    assert_eq!(
        wide_tie_page,
        fixture
            .v1
            .query_observations(&tie_query)
            .expect("V1 equal-date tie page")
    );
    let (wide_pinned_page, wide_pinned_work, wide_pinned_steps) =
        query_with_vm_steps(&fixture.compact, &pinned_query);
    assert_eq!(wide_pinned_page, old_first);
    let (wide_cursor_page, _, _) = query_with_vm_steps(&fixture.compact, &revision_zero_query);
    assert_eq!(wide_cursor_page, revision_zero);

    configure_narrow_session_index_for_test(&fixture.compact);

    let pinned_ties = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &pinned_query,
        HistoryRead::Observations { allowed: None },
        1_024,
    );
    let pinned_tie_rows: Vec<_> = pinned_ties
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter())
        .collect();
    assert_eq!(pinned_tie_rows.len(), 4096);
    assert!(
        pinned_tie_rows
            .iter()
            .any(|row| { row.event_id == "tie-0000" && row.revision == 0 })
    );
    assert!(
        !pinned_tie_rows
            .iter()
            .any(|row| { row.event_id == "tie-0000" && row.revision == 1 })
    );

    let (narrow_tie_page, narrow_tie_work, narrow_tie_steps) =
        query_with_vm_steps(&fixture.compact, &tie_query);
    assert_eq!(
        narrow_tie_page, wide_tie_page,
        "narrow index must preserve the equal-date C07 page"
    );
    let (narrow_pinned_page, narrow_pinned_work, narrow_pinned_steps) =
        query_with_vm_steps(&fixture.compact, &pinned_query);
    assert_eq!(
        narrow_pinned_page, old_first,
        "narrow index must honor the original revision snapshot"
    );
    let (narrow_cursor_page, _, _) = query_with_vm_steps(&fixture.compact, &revision_zero_query);
    assert_eq!(
        narrow_cursor_page, revision_zero,
        "narrow index must preserve exclusive revision cursor order"
    );
    assert!(
        narrow_tie_steps > wide_tie_steps.saturating_add(4096),
        "4096 equal-date rows must expose tie-group scan work: wide={wide_tie_steps}, narrow={narrow_tie_steps}"
    );
    assert!(
        narrow_pinned_steps > wide_pinned_steps.saturating_add(4096),
        "4097 newer post-snapshot rows must expose watermark scan work: wide={wide_pinned_steps}, narrow={narrow_pinned_steps}"
    );
    assert_eq!(wide_tie_work.selection_rows_fetched, 3);
    assert_eq!(wide_pinned_work.selection_rows_fetched, 3);
    assert_eq!(narrow_tie_work.selection_rows_fetched, 3);
    assert_eq!(narrow_pinned_work.selection_rows_fetched, 3);
    assert_eq!(narrow_tie_work.returned_rows, 2);
    assert_eq!(narrow_pinned_work.returned_rows, 2);

    println!(
        "c07_narrow_session_index diagnostic: equal-date rows=4096, newer post-snapshot rows=4097, \
         tie VM steps wide={wide_tie_steps} narrow={narrow_tie_steps}, \
         pinned VM steps wide={wide_pinned_steps} narrow={narrow_pinned_steps}; \
         selection rows fetched=3/3, returned rows=2/2; parity=yes, bounded-access-path=no"
    );
}

#[test]
fn v2_c07_hybrid_dense_ties_and_pinned_watermark() {
    let mut fixture = PairFixture::open("hybrid-session-index");
    let mut tied = Vec::with_capacity(4096);
    for index in 0..4094 {
        tied.push(activity(
            &format!("tie-{index:04}"),
            "hybrid-session",
            TIE_TIME,
        ));
    }
    tied.push(activity_with(
        "tie-4094",
        0,
        "hybrid-session",
        None,
        None,
        TIE_TIME,
        "revision-zero",
    ));
    tied.push(activity_with(
        "tie-4094",
        1,
        "hybrid-session",
        None,
        None,
        TIE_TIME,
        "revision-one",
    ));
    assert_eq!(tied.len(), 4096);
    for batch in tied.chunks(1_000) {
        fixture.commit_source(ALPHA, batch.to_vec());
    }

    let scoped = ObservationQuery {
        harness_id: Some(ALPHA.to_owned()),
        session_id: Some("hybrid-session".to_owned()),
        ..ObservationQuery::latest(2)
    };
    let old_first = fixture
        .v1
        .query_observations(&scoped)
        .expect("capture initial C07 snapshot");
    assert_eq!(old_first.observations.len(), 2);
    let snapshot_id = old_first.snapshot_id;
    let revision_one = fixture
        .v1
        .query_observations(&ObservationQuery {
            limit: 1,
            ..scoped.clone()
        })
        .expect("read newest tied revision");
    assert_eq!(revision_one.observations[0].event_id, "tie-4094");
    assert_eq!(revision_one.observations[0].revision, 1);
    let revision_cursor = revision_one
        .older_position()
        .expect("revision cursor is available");
    let revision_zero_query = ObservationQuery {
        before: Some(revision_cursor),
        snapshot_id: Some(snapshot_id),
        limit: 1,
        ..scoped.clone()
    };
    let revision_zero = fixture
        .v1
        .query_observations(&revision_zero_query)
        .expect("read immediately older revision");
    assert_eq!(revision_zero.observations[0].event_id, "tie-4094");
    assert_eq!(revision_zero.observations[0].revision, 0);

    let mut appended = Vec::with_capacity(4098);
    appended.push(activity_with(
        "tie-0000",
        1,
        "hybrid-session",
        None,
        None,
        TIE_TIME,
        "corrected-after-snapshot",
    ));
    for index in 0..4097 {
        appended.push(activity(
            &format!("newer-{index:05}"),
            "hybrid-session",
            TIE_TIME + 1,
        ));
    }
    for batch in appended.chunks(1_000) {
        fixture.commit_source(ALPHA, batch.to_vec());
    }

    let tie_query = ObservationQuery {
        before: Some(ObservationPosition {
            observed_at_unix_ns: TIE_TIME + 1,
            harness_id: ALPHA.to_owned(),
            event_id: "0".to_owned(),
            revision: 0,
            snapshot_id,
        }),
        snapshot_id: Some(snapshot_id),
        ..scoped.clone()
    };
    let pinned_query = ObservationQuery {
        snapshot_id: Some(snapshot_id),
        ..scoped.clone()
    };
    let (wide_tie_page, wide_tie_work, wide_tie_steps) =
        query_with_vm_steps(&fixture.compact, &tie_query);
    assert_eq!(
        wide_tie_page,
        fixture
            .v1
            .query_observations(&tie_query)
            .expect("V1 equal-date tie page")
    );
    let (wide_pinned_page, wide_pinned_work, wide_pinned_steps) =
        query_with_vm_steps(&fixture.compact, &pinned_query);
    assert_eq!(wide_pinned_page, old_first);
    let (wide_cursor_page, _, _) = query_with_vm_steps(&fixture.compact, &revision_zero_query);
    assert_eq!(wide_cursor_page, revision_zero);

    crate::v2_candidate::configure_hybrid_session_index_for_test(&fixture.compact)
        .expect("install test-only hybrid session index");
    let _hybrid = super::use_hybrid_session_index_for_test();

    super::reset_hybrid_session_index_test_work();
    let (hybrid_tie_page, hybrid_tie_work, hybrid_tie_steps) =
        query_with_vm_steps(&fixture.compact, &tie_query);
    let hybrid_tie_path = super::hybrid_session_index_test_work();
    assert_eq!(
        hybrid_tie_page, wide_tie_page,
        "hybrid index must preserve the equal-date C07 page"
    );
    assert_eq!(hybrid_tie_path.all_newer_groups_skipped, 1);
    assert_eq!(hybrid_tie_path.dense_rows_returned, 3);
    assert_eq!(hybrid_tie_path.sparse_rows_examined, 0);

    super::reset_hybrid_session_index_test_work();
    let (hybrid_pinned_page, hybrid_pinned_work, hybrid_pinned_steps) =
        query_with_vm_steps(&fixture.compact, &pinned_query);
    let hybrid_pinned_path = super::hybrid_session_index_test_work();
    assert_eq!(
        hybrid_pinned_page, old_first,
        "hybrid index must honor the original revision snapshot"
    );
    assert!(hybrid_pinned_path.all_newer_groups_skipped > 0);
    assert_eq!(hybrid_pinned_path.sparse_rows_examined, 0);
    assert!(hybrid_pinned_path.dense_rows_returned <= hybrid_pinned_work.selection_rows_fetched);

    super::reset_hybrid_session_index_test_work();
    let (hybrid_cursor_page, _, _) = query_with_vm_steps(&fixture.compact, &revision_zero_query);
    assert_eq!(
        hybrid_cursor_page, revision_zero,
        "hybrid index must preserve exclusive revision cursor order"
    );

    for (wide, hybrid, label) in [
        (wide_tie_work, hybrid_tie_work, "tie"),
        (wide_pinned_work, hybrid_pinned_work, "pinned"),
    ] {
        assert_eq!(wide.selection_rows_fetched, 3, "{label}: wide selection");
        assert_eq!(
            hybrid.selection_rows_fetched, 3,
            "{label}: hybrid selection"
        );
        assert_eq!(hybrid.returned_rows, 2, "{label}: returned page");
    }
    let no_worse_tie = hybrid_tie_steps <= wide_tie_steps;
    let no_worse_pinned = hybrid_pinned_steps <= wide_pinned_steps;
    println!(
        "c07_hybrid_session_index: tie vm wide={wide_tie_steps} hybrid={hybrid_tie_steps} \
         no_worse={no_worse_tie} path={hybrid_tie_path:?}; \
         pinned vm wide={wide_pinned_steps} hybrid={hybrid_pinned_steps} \
         no_worse={no_worse_pinned} path={hybrid_pinned_path:?}; \
         selection rows fetched=3/3, returned rows=2/2; parity=yes"
    );
}

#[test]
fn v2_c07_hybrid_promotion_is_atomic_and_replay_safe() {
    const SESSION: &str = "promotion-session";
    let mut fixture = PairFixture::open("hybrid-promotion");
    crate::v2_candidate::configure_hybrid_session_index_for_test(&fixture.compact)
        .expect("install hybrid session index before admission");

    let below_threshold: Vec<_> = (0..31)
        .map(|index| activity(&format!("promotion-{index:02}"), SESSION, TIE_TIME))
        .collect();
    fixture.commit_source(ALPHA, below_threshold);
    let group_count: i64 = fixture
        .compact
        .query_row(
            "SELECT COUNT(*) FROM agenturm_c10_dense_session_groups",
            [],
            |row| row.get(0),
        )
        .expect("group count below promotion threshold");
    let promoted_rows: i64 = fixture
        .compact
        .query_row(
            "SELECT COUNT(*) FROM agenturm_observations
             WHERE c10_test_order_promoted = 1",
            [],
            |row| row.get(0),
        )
        .expect("promoted rows below threshold");
    assert_eq!(group_count, 0);
    assert_eq!(promoted_rows, 0);

    let batch = ObservationBatch {
        request_id: "c07-hybrid-promotion-crossing".into(),
        source_id: ALPHA.into(),
        expected_cursor: fixture.cursors.get(ALPHA).cloned(),
        next_cursor: "c07-hybrid-promotion-cursor-32".into(),
        observations: vec![activity("promotion-31", SESSION, TIE_TIME)],
    };
    let fault = v2_admission::test_faults::with_faults(
        v2_admission::test_faults::FaultAction::Fail,
        v2_admission::test_faults::FaultAction::None,
    );
    let failed = v2_admission::admit_compact_batch(&mut fixture.compact, &batch);
    drop(fault);
    assert!(matches!(
        failed,
        Err(crate::v2_admission::AdmissionError::InjectedFailure)
    ));
    let after_rollback: (i64, i64, i64) = fixture
        .compact
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations),
                 (SELECT COUNT(*) FROM agenturm_c10_dense_session_groups),
                 (SELECT COUNT(*) FROM agenturm_observations
                  WHERE c10_test_order_promoted = 1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read hybrid state after rollback");
    assert_eq!(after_rollback, (31, 0, 0));

    let committed = v2_admission::admit_compact_batch(&mut fixture.compact, &batch)
        .expect("commit threshold-crossing admission");
    let sequence = match committed {
        AdmissionOutcome::Committed {
            sequence,
            inserted: 1,
        } => sequence,
        other => panic!("unexpected threshold-crossing outcome: {other:?}"),
    };
    fixture
        .v1
        .commit_batch(&batch)
        .expect("commit threshold-crossing V1 oracle batch");

    let promoted: (i64, i64, i64) = fixture
        .compact
        .query_row(
            "SELECT row_count, min_history_sequence,
                    (SELECT COUNT(*) FROM agenturm_observations
                     WHERE c10_test_order_promoted = 1)
             FROM agenturm_c10_dense_session_groups
             WHERE session_key = (
                 SELECT session_key FROM agenturm_v2_session_keys
                 WHERE source_key = (
                     SELECT source_key FROM agenturm_v2_source_keys
                     WHERE source_id = ?1
                 ) AND session_id = ?2
             ) AND observed_at_unix_ns = ?3",
            params![ALPHA.as_bytes(), SESSION.as_bytes(), TIE_TIME as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read promoted group");
    assert_eq!(promoted.0, 32);
    assert_eq!(promoted.2, 32);
    assert!(promoted.1 > 0);

    let replay = v2_admission::admit_compact_batch(&mut fixture.compact, &batch)
        .expect("replay threshold-crossing request");
    assert_eq!(replay, AdmissionOutcome::Replay { sequence });
    let after_replay: (i64, i64, i64) = fixture
        .compact
        .query_row(
            "SELECT
                 (SELECT COUNT(*) FROM agenturm_observations),
                 (SELECT COUNT(*) FROM agenturm_c10_dense_session_groups),
                 (SELECT row_count FROM agenturm_c10_dense_session_groups
                  WHERE observed_at_unix_ns = ?1)",
            [TIE_TIME as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read hybrid state after replay");
    assert_eq!(after_replay, (32, 1, 32));
}

#[test]
fn v2_c07_hybrid_preserves_authorization_and_global_source_ties() {
    let mut fixture = PairFixture::open("hybrid-auth");
    for source in [ALPHA, BETA] {
        fixture.commit_source(
            source,
            (0..40)
                .map(|index| {
                    activity(
                        &format!("shared-{index:02}"),
                        "shared-hybrid-session",
                        TIE_TIME,
                    )
                })
                .collect(),
        );
    }
    let both = BTreeSet::from([
        ExtensionId::parse(ALPHA).unwrap(),
        ExtensionId::parse(BETA).unwrap(),
    ]);
    let only_alpha = BTreeSet::from([ExtensionId::parse(ALPHA).unwrap()]);
    let denied = BTreeSet::from([ExtensionId::parse(GAMMA).unwrap()]);
    let query = ObservationQuery {
        session_id: Some("shared-hybrid-session".into()),
        ..ObservationQuery::latest(7)
    };
    let wide_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &query,
        HistoryRead::Observations {
            allowed: Some(&both),
        },
        7,
    );

    crate::v2_candidate::configure_hybrid_session_index_for_test(&fixture.compact)
        .expect("install hybrid session index");
    let _hybrid = super::use_hybrid_session_index_for_test();
    let hybrid_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &query,
        HistoryRead::Observations {
            allowed: Some(&both),
        },
        7,
    );
    assert_eq!(hybrid_pages, wide_pages);

    for allowed in [&only_alpha, &denied] {
        let expected = fixture
            .v1
            .query_observations_from_sources(&query, allowed)
            .expect("V1 authorized history");
        let actual = query_observations_from_sources(&fixture.compact, &query, allowed)
            .expect("hybrid authorized history");
        assert_eq!(actual, expected);
    }
    let flattened: Vec<_> = hybrid_pages
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter())
        .collect();
    assert!(
        flattened
            .windows(2)
            .all(|pair| ordering_key(pair[0]) <= ordering_key(pair[1]))
    );
}

#[test]
fn v2_c07_limits() {
    let mut fixture = PairFixture::open("limits");
    fixture.commit_source(
        ALPHA,
        vec![
            activity("valid-newest", "limit-session", 300),
            activity("valid-middle", "limit-session", 200),
            activity("oversized-oldest", "limit-session", 100),
        ],
    );
    let max_query = ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS);
    let all = query_observations(&fixture.compact, &max_query).expect("supported maximum limit");
    assert_eq!(all.observations.len(), 3);
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(0)),
        Err(StoreError::Invalid("observation page limit is invalid"))
    ));
    assert!(matches!(
        query_observations(
            &fixture.compact,
            &ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS + 1)
        ),
        Err(StoreError::Invalid("observation page limit is invalid"))
    ));
    assert!(matches!(
        query_host_history(&fixture.compact, &ObservationQuery::latest(65), None),
        Err(StoreError::Invalid(
            "invalid host history scope or page limit"
        ))
    ));
    let max_host = query_host_history(&fixture.compact, &ObservationQuery::latest(64), None)
        .expect("supported host maximum limit");
    assert!(max_host.observations.is_empty());
    let snapshot = all.snapshot_id;
    let newest = query_observations(
        &fixture.compact,
        &ObservationQuery {
            harness_id: Some(ALPHA.into()),
            session_id: Some("limit-session".into()),
            ..ObservationQuery::latest(1)
        },
    )
    .expect("newest row cursor source");
    let position = ObservationPosition {
        observed_at_unix_ns: newest.observations[0].observed_at_unix_ns,
        harness_id: ALPHA.into(),
        event_id: newest.observations[0].event_id.clone(),
        revision: newest.observations[0].revision,
        snapshot_id: snapshot,
    };

    // Oversized malformed-in-size kind payload on an older row.
    let base_json = r#"{"kind":"activity","category":"work"}"#;
    let oversized = format!("{base_json}{}", " ".repeat(MAX_KIND_JSON_BYTES));
    assert!(oversized.len() > MAX_KIND_JSON_BYTES);
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json=?1 WHERE event_id='oversized-oldest'",
            params![oversized],
        )
        .expect("corrupt oversized kind payload");

    // Request page and cursor byte limits reject before any decode.
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(0)),
        Err(StoreError::Invalid("observation page limit is invalid"))
    ));
    assert!(matches!(
        query_observations(
            &fixture.compact,
            &ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS + 1)
        ),
        Err(StoreError::Invalid("observation page limit is invalid"))
    ));
    let oversized_cursor = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: Some(ObservationPosition {
            event_id: "e".repeat(257),
            ..position.clone()
        }),
        snapshot_id: Some(snapshot),
        limit: 1,
    };
    assert!(matches!(
        query_observations(&fixture.compact, &oversized_cursor),
        Err(StoreError::Invalid("event ID"))
    ));

    // Page limit selects only newest rows and decodes only those rows; an
    // oversized older row outside the page is never decoded.
    let limit_two = ObservationQuery::latest(2);
    let (page_two, work) = query_core(&fixture.compact, &limit_two, CoreOptions::default(), None)
        .expect("older oversized row outside page must not be decoded");
    assert_eq!(page_two.observations.len(), 2);
    assert_eq!(
        page_two
            .observations
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["valid-middle", "valid-newest"]
    );
    assert_eq!(work.returned_rows, 2);
    assert_eq!(work.decoded_rows, 2);
    assert!(work.selection_rows_fetched <= 3);
    assert!(work.head_seeks <= 1);
    assert_eq!(work.source_lookups, 0);

    let limit_three = ObservationQuery::latest(3);
    let error = query_observations(&fixture.compact, &limit_three)
        .expect_err("selected oversized stored kind must fail before JSON decode");
    assert!(
        matches!(
            error,
            StoreError::Invalid("stored observation kind exceeds byte limit")
        ),
        "unexpected oversized error: {error}"
    );

    // Exact lawful byte boundary is accepted; one byte over is refused.
    let padded = format!(
        "{base_json}{}",
        " ".repeat(MAX_KIND_JSON_BYTES - base_json.len())
    );
    assert_eq!(padded.len(), MAX_KIND_JSON_BYTES);
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json=?1 WHERE event_id='oversized-oldest'",
            params![padded],
        )
        .expect("set exact byte boundary payload");
    let boundary_page = query_observations(&fixture.compact, &limit_three)
        .expect("exact byte boundary payload is accepted");
    assert_eq!(boundary_page.observations.len(), 3);
    assert!(matches!(
        &boundary_page.observations[0].kind,
        ObservationKind::Activity { category } if category == "work"
    ));
    let over_boundary = format!("{padded} ");
    assert!(over_boundary.len() > MAX_KIND_JSON_BYTES);
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_json=?1 WHERE event_id='oversized-oldest'",
            params![over_boundary],
        )
        .expect("set over byte boundary payload");
    assert!(matches!(
        query_observations(&fixture.compact, &limit_three),
        Err(StoreError::Invalid(
            "stored observation kind exceeds byte limit"
        ))
    ));
}

#[test]
fn v2_c07_codes() {
    let mut fixture = PairFixture::open("codes");
    fixture.commit_source(
        ALPHA,
        vec![
            stored_row(
                "code-run",
                0,
                Some("session-codes"),
                None,
                Some("turn-code"),
                None,
                100,
                StoredKind::Lifecycle {
                    state: "running".into(),
                    reason_code: None,
                },
            ),
            stored_row(
                "code-done",
                0,
                Some("session-codes"),
                Some("worker-a"),
                Some("turn-code"),
                None,
                200,
                StoredKind::Lifecycle {
                    state: "completed".into(),
                    reason_code: Some("done".into()),
                },
            ),
            activity("code-act", "session-codes", 300),
            stored_row(
                "code-diag",
                0,
                None,
                None,
                None,
                None,
                50,
                StoredKind::Diagnostic {
                    code: "possible_source_gap".into(),
                    severity: "warning".into(),
                },
            ),
        ],
    );
    let page = query_observations(&fixture.compact, &ObservationQuery::latest(10))
        .expect("decode compact rows");
    assert_eq!(page.observations.len(), 4);
    assert!(page.observations.iter().any(|row| matches!(
        &row.kind,
        ObservationKind::Lifecycle { state, reason_code }
            if state == "completed" && reason_code.as_deref() == Some("done")
    )));
    assert!(
        page.observations
            .iter()
            .any(|row| matches!(row.kind, ObservationKind::Activity { .. }))
    );
    assert!(page.observations.iter().any(|row| matches!(
        &row.kind,
        ObservationKind::Diagnostic { code, severity }
            if code == "possible_source_gap" && severity == "warning"
    )));
    let diagnostic = page
        .observations
        .iter()
        .find(|row| row.event_id == "code-diag")
        .expect("source diagnostic present");
    assert!(diagnostic.identity.session_id.is_none());
    assert!(diagnostic.identity.worker_id.is_none());
    assert!(diagnostic.identity.turn_id.is_none());
    assert!(diagnostic.identity.operation_id.is_none());

    // Unsupported kind code fails closed instead of falling back.
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_code=999, state_code=NULL
             WHERE event_id='code-act'",
            [],
        )
        .expect("corrupt kind code");
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(10)),
        Err(StoreError::Invalid("stored observation kind is invalid"))
    ));
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET kind_code=?1, state_code=NULL
             WHERE event_id='code-act'",
            params![crate::v2_kind::KIND_CODE_ACTIVITY],
        )
        .expect("restore kind code");

    // Lifecycle payload/state code mismatch fails closed.
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET state_code=?1 WHERE event_id='code-run'",
            params![crate::v2_kind::STATE_CODE_COMPLETED],
        )
        .expect("corrupt lifecycle state code");
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(10)),
        Err(StoreError::Invalid("stored observation kind is invalid"))
    ));
    fixture
        .compact
        .execute(
            "UPDATE agenturm_observations SET state_code=?1 WHERE event_id='code-run'",
            params![crate::v2_kind::STATE_CODE_RUNNING],
        )
        .expect("restore lifecycle state code");

    // Corrupt dictionary identity is rejected when reverse-mapped.
    fixture
        .compact
        .execute("UPDATE agenturm_v2_session_keys SET session_id = X'FF'", [])
        .expect("corrupt session dictionary bytes");
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(10)),
        Err(StoreError::Invalid("stored session ID is invalid"))
    ));
    fixture
        .compact
        .execute(
            "UPDATE agenturm_v2_session_keys SET session_id = ?1",
            params![b"session-codes".as_slice()],
        )
        .expect("restore session dictionary bytes");
    fixture
        .compact
        .execute("UPDATE agenturm_v2_source_keys SET source_id = X'FF'", [])
        .expect("corrupt source dictionary bytes");
    assert!(matches!(
        query_observations(&fixture.compact, &ObservationQuery::latest(10)),
        Err(StoreError::Invalid("stored source ID is invalid"))
    ));
}

#[test]
fn v2_c07_parity() {
    let fixture = seed_main_fixture();
    let allowed_alpha = BTreeSet::from([ExtensionId::parse(ALPHA).unwrap()]);
    let allowed_mixed = BTreeSet::from([
        ExtensionId::parse(ALPHA).unwrap(),
        ExtensionId::parse(GAMMA).unwrap(),
    ]);
    let allowed_other = BTreeSet::from([ExtensionId::parse(GAMMA).unwrap()]);
    let allowed_host = BTreeSet::from([ExtensionId::parse(HOST).unwrap()]);
    let empty_allowed = BTreeSet::new();
    let base = ObservationQuery::latest(1);
    let source_alpha = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        ..base.clone()
    };
    let source_beta_session = ObservationQuery {
        harness_id: Some(BETA.into()),
        session_id: Some("session-shared".into()),
        ..base.clone()
    };
    let session_only = ObservationQuery {
        session_id: Some("session-shared".into()),
        ..base.clone()
    };
    let worker_turn_scope = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("session-worker".into()),
        ..base.clone()
    };
    let turn_scope = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("session-shared".into()),
        ..base.clone()
    };
    let host_scope = ObservationQuery {
        harness_id: Some(HOST.into()),
        ..base.clone()
    };
    let scopes: Vec<(ObservationQuery, HistoryRead<'_>)> = vec![
        (base.clone(), HistoryRead::Observations { allowed: None }),
        (
            base.clone(),
            HistoryRead::Observations {
                allowed: Some(&allowed_alpha),
            },
        ),
        (
            base.clone(),
            HistoryRead::Observations {
                allowed: Some(&allowed_mixed),
            },
        ),
        (
            base.clone(),
            HistoryRead::Observations {
                allowed: Some(&empty_allowed),
            },
        ),
        (
            source_alpha.clone(),
            HistoryRead::Observations { allowed: None },
        ),
        (
            source_alpha.clone(),
            HistoryRead::Observations {
                allowed: Some(&allowed_other),
            },
        ),
        (
            source_alpha.clone(),
            HistoryRead::Observations {
                allowed: Some(&allowed_alpha),
            },
        ),
        (
            source_beta_session.clone(),
            HistoryRead::Observations { allowed: None },
        ),
        (
            session_only.clone(),
            HistoryRead::Observations { allowed: None },
        ),
        (
            worker_turn_scope.clone(),
            HistoryRead::Observations {
                allowed: Some(&allowed_mixed),
            },
        ),
        (turn_scope.clone(), HistoryRead::Turn("turn-a")),
        (
            worker_turn_scope.clone(),
            HistoryRead::WorkerTurn("turn-a", None),
        ),
        (
            worker_turn_scope.clone(),
            HistoryRead::WorkerTurn("turn-a", Some("worker-a")),
        ),
        (
            worker_turn_scope.clone(),
            HistoryRead::WorkerTurn("turn-a", Some("worker-b")),
        ),
        (worker_turn_scope.clone(), HistoryRead::Worker(None)),
        (
            worker_turn_scope.clone(),
            HistoryRead::Worker(Some("worker-a")),
        ),
        (
            worker_turn_scope.clone(),
            HistoryRead::Worker(Some("worker-b")),
        ),
        (
            ObservationQuery {
                harness_id: Some("fixture.c07-missing".into()),
                ..base.clone()
            },
            HistoryRead::Observations { allowed: None },
        ),
        (
            ObservationQuery {
                harness_id: Some(ALPHA.into()),
                session_id: Some("missing-session".into()),
                ..base.clone()
            },
            HistoryRead::Observations { allowed: None },
        ),
        (
            ObservationQuery {
                harness_id: Some(ALPHA.into()),
                session_id: Some("session-shared".into()),
                ..base.clone()
            },
            HistoryRead::Turn("missing-turn"),
        ),
        (
            ObservationQuery {
                harness_id: Some(ALPHA.into()),
                session_id: Some("session-shared".into()),
                ..base.clone()
            },
            HistoryRead::Worker(Some("missing-worker")),
        ),
        (base.clone(), HistoryRead::Host { allowed: None }),
        (host_scope, HistoryRead::Host { allowed: None }),
        (
            base.clone(),
            HistoryRead::Host {
                allowed: Some(&allowed_host),
            },
        ),
        (
            base.clone(),
            HistoryRead::Host {
                allowed: Some(&empty_allowed),
            },
        ),
    ];
    let limits = [1usize, 7, 64, MAX_DURABLE_SNAPSHOT_OBSERVATIONS];
    let mut page_comparisons = 0usize;
    let mut row_comparisons = 0usize;
    let mut nonempty_scopes = 0usize;
    for (query, read) in &scopes {
        let host_scope = matches!(read, HistoryRead::Host { .. });
        for &limit in &limits {
            if host_scope && limit > crate::MAX_HOST_HISTORY_PAGE {
                continue;
            }
            let pages = walk_compare(&fixture.v1, &fixture.compact, query, *read, limit);
            page_comparisons += pages.len();
            let rows: usize = pages.iter().map(|page| page.observations.len()).sum();
            row_comparisons += rows;
            if rows > 0 {
                nonempty_scopes += 1;
            }
        }
    }
    assert!(nonempty_scopes > 10);
    assert!(row_comparisons > 100);
    println!(
        "v2_c07_parity scopes={} page_comparisons={} row_comparisons={} nonempty_scope_limit_pairs={}",
        scopes.len(),
        page_comparisons,
        row_comparisons,
        nonempty_scopes
    );

    // Negative parity controls: invalid limits, identifiers, cursors, scope
    // combinations and future snapshots report the same V1 error text.
    let snapshot = query_observations(&fixture.compact, &ObservationQuery::latest(1))
        .expect("current snapshot")
        .snapshot_id;
    let valid_cursor = ObservationPosition {
        observed_at_unix_ns: 1_000_000,
        harness_id: ALPHA.into(),
        event_id: "alpha-act-00".into(),
        revision: 0,
        snapshot_id: snapshot,
    };
    let future = ReadSnapshot::new(snapshot.watermark() + 50, snapshot.incarnation());
    let invalid_queries = vec![
        (
            ObservationQuery::latest(0),
            HistoryRead::Observations { allowed: None },
            "limit zero",
        ),
        (
            ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS + 1),
            HistoryRead::Observations { allowed: None },
            "limit over maximum",
        ),
        (
            ObservationQuery {
                harness_id: Some("Bad ID".into()),
                ..ObservationQuery::latest(1)
            },
            HistoryRead::Observations { allowed: None },
            "invalid harness",
        ),
        (
            ObservationQuery {
                session_id: Some("bad session".into()),
                ..ObservationQuery::latest(1)
            },
            HistoryRead::Observations { allowed: None },
            "invalid session",
        ),
        (
            ObservationQuery {
                harness_id: None,
                session_id: None,
                before: Some(ObservationPosition {
                    event_id: "bad event".into(),
                    ..valid_cursor.clone()
                }),
                snapshot_id: Some(snapshot),
                limit: 1,
            },
            HistoryRead::Observations { allowed: None },
            "invalid cursor event",
        ),
        (
            ObservationQuery {
                harness_id: None,
                session_id: None,
                before: Some(valid_cursor.clone()),
                snapshot_id: None,
                limit: 1,
            },
            HistoryRead::Observations { allowed: None },
            "cursor snapshot mismatch",
        ),
        (
            ObservationQuery {
                snapshot_id: Some(future),
                ..ObservationQuery::latest(1)
            },
            HistoryRead::Observations { allowed: None },
            "future snapshot",
        ),
        (
            ObservationQuery {
                harness_id: Some(ALPHA.into()),
                session_id: None,
                before: None,
                snapshot_id: None,
                limit: 1,
            },
            HistoryRead::Turn("turn-a"),
            "turn requires source and session",
        ),
        (
            ObservationQuery::latest(1),
            HistoryRead::Turn("turn-a"),
            "turn missing source/session",
        ),
        (
            ObservationQuery::latest(1),
            HistoryRead::Worker(None),
            "worker requires source and session",
        ),
        (
            ObservationQuery {
                harness_id: Some(ALPHA.into()),
                ..ObservationQuery::latest(1)
            },
            HistoryRead::Host { allowed: None },
            "host history rejects non-host source",
        ),
        (
            ObservationQuery {
                session_id: Some("session-shared".into()),
                ..ObservationQuery::latest(1)
            },
            HistoryRead::Host { allowed: None },
            "host history rejects session filter",
        ),
        (
            ObservationQuery::latest(65),
            HistoryRead::Host { allowed: None },
            "host limit over maximum",
        ),
    ];
    for (query, read, label) in &invalid_queries {
        assert_error_parity(&fixture.v1, &fixture.compact, query, *read, label);
    }

    // Scoped cross-source cursor is the only intentional stricter refusal.
    let scoped_wrong_source = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: None,
        before: Some(ObservationPosition {
            harness_id: BETA.into(),
            ..valid_cursor
        }),
        snapshot_id: Some(snapshot),
        limit: 1,
    };
    assert!(matches!(
        query_observations(&fixture.compact, &scoped_wrong_source),
        Err(StoreError::Invalid("query cursor source does not match"))
    ));
}

#[test]
fn v2_c07_empty() {
    let fixture = PairFixture::open("empty");
    for limit in [1usize, MAX_DURABLE_SNAPSHOT_OBSERVATIONS] {
        let query = ObservationQuery::latest(limit);
        let left = fixture
            .v1
            .query_observations(&query)
            .expect("v1 empty page");
        let right = query_observations(&fixture.compact, &query).expect("v2 empty page");
        assert_eq!(right, left);
        assert!(right.observations.is_empty());
        assert!(!right.has_more);
    }
    let host_query = ObservationQuery::latest(1);
    assert_eq!(
        query_host_history(&fixture.compact, &host_query, None).expect("v2 empty host"),
        fixture
            .v1
            .query_host_history(&host_query, None)
            .expect("v1 empty host")
    );
    let scoped = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("missing".into()),
        before: None,
        snapshot_id: None,
        limit: 7,
    };
    assert_eq!(
        query_observations(&fixture.compact, &scoped).expect("v2 missing scope"),
        fixture
            .v1
            .query_observations(&scoped)
            .expect("v1 missing scope")
    );
    assert_eq!(
        query_turn_observations(&fixture.compact, &scoped, "turn").expect("v2 empty turn"),
        fixture
            .v1
            .query_turn_observations(&scoped, "turn")
            .expect("v1 empty turn")
    );
    assert_eq!(
        query_worker_turn_observations(&fixture.compact, &scoped, "turn", None)
            .expect("v2 empty worker turn"),
        fixture
            .v1
            .query_worker_turn_observations(&scoped, "turn", None)
            .expect("v1 empty worker turn")
    );
    assert_eq!(
        query_worker_observations(&fixture.compact, &scoped, None).expect("v2 empty workerless"),
        fixture
            .v1
            .query_worker_observations(&scoped, None)
            .expect("v1 empty workerless")
    );
    let future_query = ObservationQuery {
        snapshot_id: Some(ReadSnapshot::new(1, None)),
        ..ObservationQuery::latest(1)
    };
    assert!(
        matches!(
            query_observations(&fixture.compact, &future_query),
            Err(StoreError::Invalid("query snapshot ID is from the future"))
        ),
        "empty store still refuses future snapshot"
    );
}

#[test]
fn v2_c07_read_only() {
    let mut fixture = PairFixture::open("read-only");
    fixture.commit_source(
        ALPHA,
        vec![
            activity("ro-1", "read-only-session", 100),
            activity_with(
                "ro-2",
                0,
                "read-only-session",
                Some("worker-a"),
                Some("turn-a"),
                200,
                "work",
            ),
        ],
    );
    let reader = Connection::open_with_flags(
        fixture._scratch.compact_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open compact read-only connection");
    let query = ObservationQuery::latest(1);
    let first = query_observations(&reader, &query).expect("read-only first page");
    assert_eq!(
        first,
        fixture
            .v1
            .query_observations(&query)
            .expect("v1 first page")
    );
    assert!(first.has_more);
    let cursor = first.older_position().expect("cursor");
    let older_query = ObservationQuery {
        before: Some(cursor),
        snapshot_id: Some(first.snapshot_id),
        limit: 1,
        harness_id: None,
        session_id: None,
    };
    let older = query_observations(&reader, &older_query).expect("read-only older page");
    assert_eq!(older.observations.len(), 1);
    assert!(!older.has_more);
    assert_eq!(older.snapshot_id, first.snapshot_id);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SqlReadWork {
    fullscan_steps: i32,
    sort: i32,
    vm_steps: i32,
}

fn explain_stream_plan(connection: &Connection, sql: &str, bindings: &[Value]) -> String {
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .expect("prepare stream plan");
    let rows = statement
        .query_map(params_from_iter(bindings.iter().cloned()), |row| {
            row.get::<_, String>(3)
        })
        .expect("explain stream plan rows");
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect stream plan")
        .join("\n")
}

fn run_stream_sql(connection: &Connection, sql: &str, bindings: &[Value]) -> (usize, SqlReadWork) {
    let mut statement = connection.prepare(sql).expect("prepare stream work query");
    let rows = statement
        .query_map(params_from_iter(bindings.iter().cloned()), |_row| Ok(()))
        .expect("run stream work query");
    let mut row_count = 0usize;
    for row in rows {
        row.expect("consume stream work row");
        row_count += 1;
    }
    let work = SqlReadWork {
        fullscan_steps: statement.get_status(rusqlite::StatementStatus::FullscanStep),
        sort: statement.get_status(rusqlite::StatementStatus::Sort),
        vm_steps: statement.get_status(rusqlite::StatementStatus::VmStep),
    };
    (row_count, work)
}

fn assert_session_stream_plan(plan: &str, label: &str) {
    assert!(
        plan.contains("USING INDEX agenturm_observations_by_session")
            || plan.contains("USING COVERING INDEX agenturm_observations_by_session"),
        "{label}: expected agenturm_observations_by_session:\n{plan}"
    );
    assert!(
        !plan.contains(v2_indexes::BY_SOURCE_TIME_INDEX_NAME),
        "{label}: source-time index must not be chosen:\n{plan}"
    );
    assert!(
        !plan.contains("TEMP B-TREE"),
        "{label}: plan must not build a temporary B-tree:\n{plan}"
    );
    for line in plan.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("SCAN ") {
            assert!(
                rest.contains("USING INDEX") || rest.contains("USING COVERING INDEX"),
                "{label}: full scan in plan:\n{plan}"
            );
        }
    }
}

#[test]
fn v2_c07_session_index() {
    let mut fixture = PairFixture::open("session-index");
    let alpha_sparse = vec![
        activity_with(
            "sparse-workerless-old",
            0,
            "session-sparse",
            None,
            None,
            50,
            "main",
        ),
        activity_with(
            "sparse-workerless-turn",
            0,
            "session-sparse",
            None,
            Some("turn-sparse"),
            100,
            "main",
        ),
        activity_with(
            "sparse-worker-a-turn",
            0,
            "session-sparse",
            Some("worker-a"),
            Some("turn-sparse"),
            200,
            "worker",
        ),
        activity_with(
            "sparse-worker-b-noturn",
            0,
            "session-sparse",
            Some("worker-b"),
            None,
            300,
            "worker",
        ),
    ];
    let mut alpha_rows: Vec<StoredObservation> = (0..1200usize)
        .map(|index| {
            activity_with(
                &format!("alpha-filler-{index:04}"),
                0,
                &format!("alpha-filler-session-{:02}", index % 16),
                None,
                None,
                10_000 + index as u64,
                "filler",
            )
        })
        .collect();
    alpha_rows.extend(alpha_sparse);
    fixture.commit_source(ALPHA, alpha_rows);
    let mut beta_rows: Vec<StoredObservation> = (0..300usize)
        .map(|index| {
            activity_with(
                &format!("beta-filler-{index:04}"),
                0,
                &format!("beta-filler-session-{:02}", index % 12),
                None,
                None,
                20_000 + index as u64,
                "filler",
            )
        })
        .collect();
    beta_rows.push(activity_with(
        "beta-sparse-worker-a-turn",
        0,
        "session-sparse",
        Some("worker-a"),
        Some("turn-sparse"),
        150,
        "beta",
    ));
    fixture.commit_source(BETA, beta_rows);

    let source_key = |source: &str| -> i64 {
        fixture
            .compact
            .query_row(
                "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
                params![source.as_bytes()],
                |row| row.get(0),
            )
            .expect("resolve sparse fixture source key")
    };
    let session_key = |source_key: i64| -> i64 {
        fixture
            .compact
            .query_row(
                "SELECT session_key FROM agenturm_v2_session_keys
                 WHERE source_key = ?1 AND session_id = ?2",
                params![source_key, "session-sparse".as_bytes()],
                |row| row.get(0),
            )
            .expect("resolve sparse fixture session key")
    };
    let alpha_source_key = source_key(ALPHA);
    let beta_source_key = source_key(BETA);
    let alpha_session_key = session_key(alpha_source_key);
    let beta_session_key = session_key(beta_source_key);
    let (_, watermark) = v2_admission::resolve_compact_snapshot(&fixture.compact, None)
        .expect("resolve sparse fixture snapshot");

    const PAGE_LIMIT: usize = 2;
    const READ_LIMIT: usize = PAGE_LIMIT + 1;
    let scope_options: Vec<(&str, CoreOptions<'_>)> = vec![
        ("session", CoreOptions::default()),
        (
            "turn",
            CoreOptions {
                turn_id: Some("turn-sparse"),
                worker_filter: None,
                host_history: false,
            },
        ),
        (
            "worker-turn-a",
            CoreOptions {
                turn_id: Some("turn-sparse"),
                worker_filter: Some(Some("worker-a")),
                host_history: false,
            },
        ),
        (
            "workerless-turn",
            CoreOptions {
                turn_id: Some("turn-sparse"),
                worker_filter: Some(None),
                host_history: false,
            },
        ),
        (
            "worker-a",
            CoreOptions {
                turn_id: None,
                worker_filter: Some(Some("worker-a")),
                host_history: false,
            },
        ),
        (
            "workerless",
            CoreOptions {
                turn_id: None,
                worker_filter: Some(None),
                host_history: false,
            },
        ),
        (
            "worker-b",
            CoreOptions {
                turn_id: None,
                worker_filter: Some(Some("worker-b")),
                host_history: false,
            },
        ),
    ];
    let source_streams = [
        (ALPHA, alpha_source_key, alpha_session_key),
        (BETA, beta_source_key, beta_session_key),
    ];
    let mut max_vm_steps = 0i32;
    for (label, options) in &scope_options {
        for (source_id, source_key, session_key) in source_streams {
            let stream = SourceStream {
                source_key,
                source_id: source_id.to_owned(),
                session_key: Some(session_key),
            };
            let (sql, bindings) =
                build_stream_query(&stream, *options, watermark, CursorFilter::None, READ_LIMIT)
                    .expect("build session stream plan query");
            let plan = explain_stream_plan(&fixture.compact, &sql, &bindings);
            let plan_label = format!("{label}/{source_id}");
            assert_session_stream_plan(&plan, &plan_label);
            let (selected, work) = run_stream_sql(&fixture.compact, &sql, &bindings);
            assert!(
                selected <= READ_LIMIT,
                "{plan_label}: selected rows exceed page read limit: {selected}"
            );
            assert_eq!(work.sort, 0, "{plan_label}: temporary sort: {work:?}");
            assert!(
                work.fullscan_steps <= 8,
                "{plan_label}: unbounded scan steps: {work:?}"
            );
            assert!(
                work.vm_steps < 500,
                "{plan_label}: unbounded VM work: {work:?}"
            );
            max_vm_steps = max_vm_steps.max(work.vm_steps);
            println!(
                "v2_c07_session_index plan scope={plan_label} selected={selected} work={work:?} plan={plan}"
            );
        }
    }
    // Cursor plans keep the same session index and ordering.
    let alpha_stream = SourceStream {
        source_key: alpha_source_key,
        source_id: ALPHA.to_owned(),
        session_key: Some(alpha_session_key),
    };
    let (cursor_sql, cursor_bindings) = build_stream_query(
        &alpha_stream,
        CoreOptions::default(),
        watermark,
        CursorFilter::Tuple {
            observed_at: 300,
            event_id: "sparse-worker-b-noturn",
            revision: 0,
        },
        READ_LIMIT,
    )
    .expect("build cursored session stream query");
    let cursor_plan = explain_stream_plan(&fixture.compact, &cursor_sql, &cursor_bindings);
    assert_session_stream_plan(&cursor_plan, "session-cursor");
    let (cursor_selected, cursor_work) =
        run_stream_sql(&fixture.compact, &cursor_sql, &cursor_bindings);
    assert!(cursor_selected <= READ_LIMIT);
    assert_eq!(cursor_work.sort, 0);
    assert!(cursor_work.fullscan_steps <= 8);
    assert!(cursor_work.vm_steps < 500);

    let allowed_alpha = BTreeSet::from([ExtensionId::parse(ALPHA).unwrap()]);
    let allowed_beta = BTreeSet::from([ExtensionId::parse(BETA).unwrap()]);
    let allowed_both = BTreeSet::from([
        ExtensionId::parse(ALPHA).unwrap(),
        ExtensionId::parse(BETA).unwrap(),
    ]);
    let allowed_empty = BTreeSet::new();
    let base = ObservationQuery::latest(PAGE_LIMIT);
    let scoped = ObservationQuery {
        harness_id: Some(ALPHA.into()),
        session_id: Some("session-sparse".into()),
        ..base.clone()
    };
    let global = ObservationQuery {
        harness_id: None,
        session_id: Some("session-sparse".into()),
        ..base.clone()
    };

    let bounded_source_work = |work: &HistoryReadWork, label: &str| {
        assert_eq!(work.source_pages, 0, "{label}: work={work:?}");
        assert_eq!(work.source_lookups, 1, "{label}: work={work:?}");
        assert_eq!(work.source_metadata_rows, 1, "{label}: work={work:?}");
        assert_eq!(work.session_lookups, 1, "{label}: work={work:?}");
        assert_eq!(work.head_seeks, 1, "{label}: work={work:?}");
        assert_eq!(work.next_seeks, 0, "{label}: work={work:?}");
        assert!(
            work.selection_rows_fetched <= READ_LIMIT,
            "{label}: work={work:?}"
        );
    };

    let pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &scoped,
        HistoryRead::Observations { allowed: None },
        PAGE_LIMIT,
    );
    let rows: Vec<_> = pages
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter().cloned())
        .collect();
    assert_eq!(
        rows.iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "sparse-workerless-old",
            "sparse-workerless-turn",
            "sparse-worker-a-turn",
            "sparse-worker-b-noturn",
        ]
    );
    let allowed_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &scoped,
        HistoryRead::Observations {
            allowed: Some(&allowed_alpha),
        },
        PAGE_LIMIT,
    );
    assert_eq!(
        allowed_pages
            .iter()
            .map(|page| page.observations.len())
            .sum::<usize>(),
        rows.len()
    );
    let denied_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &scoped,
        HistoryRead::Observations {
            allowed: Some(&allowed_beta),
        },
        PAGE_LIMIT,
    );
    assert!(denied_pages.iter().all(|page| page.observations.is_empty()));

    let global_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &global,
        HistoryRead::Observations { allowed: None },
        PAGE_LIMIT,
    );
    let global_rows: Vec<_> = global_pages
        .iter()
        .rev()
        .flat_map(|page| page.observations.iter().cloned())
        .collect();
    assert_eq!(
        global_rows
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "sparse-workerless-old",
            "sparse-workerless-turn",
            "beta-sparse-worker-a-turn",
            "sparse-worker-a-turn",
            "sparse-worker-b-noturn",
        ]
    );
    for (allowed, expected_count) in [
        (&allowed_alpha, rows.len()),
        (&allowed_both, global_rows.len()),
    ] {
        let global_pages = walk_compare(
            &fixture.v1,
            &fixture.compact,
            &global,
            HistoryRead::Observations {
                allowed: Some(allowed),
            },
            PAGE_LIMIT,
        );
        let global_count: usize = global_pages
            .iter()
            .map(|page| page.observations.len())
            .sum();
        assert_eq!(global_count, expected_count);
    }
    let beta_global_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &global,
        HistoryRead::Observations {
            allowed: Some(&allowed_beta),
        },
        PAGE_LIMIT,
    );
    let beta_global_rows: Vec<_> = beta_global_pages
        .iter()
        .flat_map(|page| page.observations.iter())
        .collect();
    assert_eq!(beta_global_rows.len(), 1);
    assert_eq!(beta_global_rows[0].event_id, "beta-sparse-worker-a-turn");
    let empty_pages = walk_compare(
        &fixture.v1,
        &fixture.compact,
        &global,
        HistoryRead::Observations {
            allowed: Some(&allowed_empty),
        },
        PAGE_LIMIT,
    );
    assert!(empty_pages.iter().all(|page| page.observations.is_empty()));

    let assert_turn = |read: HistoryRead<'_>, expected: &[&str], label: &str| {
        let pages = walk_compare(&fixture.v1, &fixture.compact, &scoped, read, PAGE_LIMIT);
        let events: Vec<String> = pages
            .iter()
            .rev()
            .flat_map(|page| page.observations.iter())
            .map(|row| row.event_id.clone())
            .collect();
        assert_eq!(events, expected, "{label}");
        pages
            .iter()
            .rev()
            .flat_map(|page| page.observations.iter().cloned())
            .collect::<Vec<_>>()
    };
    let turn_rows = assert_turn(
        HistoryRead::Turn("turn-sparse"),
        &["sparse-workerless-turn", "sparse-worker-a-turn"],
        "turn parity",
    );
    assert!(
        turn_rows
            .iter()
            .all(|row| { row.identity.turn_id.as_deref() == Some("turn-sparse") })
    );
    let worker_turn_a = assert_turn(
        HistoryRead::WorkerTurn("turn-sparse", Some("worker-a")),
        &["sparse-worker-a-turn"],
        "worker turn parity",
    );
    assert_eq!(
        worker_turn_a[0].identity.worker_id.as_deref(),
        Some("worker-a")
    );
    let worker_turn_none = assert_turn(
        HistoryRead::WorkerTurn("turn-sparse", None),
        &["sparse-workerless-turn"],
        "workerless turn parity",
    );
    assert!(worker_turn_none[0].identity.worker_id.is_none());
    let worker_a = assert_turn(
        HistoryRead::Worker(Some("worker-a")),
        &["sparse-worker-a-turn"],
        "worker parity",
    );
    assert_eq!(worker_a[0].identity.worker_id.as_deref(), Some("worker-a"));
    let worker_b = assert_turn(
        HistoryRead::Worker(Some("worker-b")),
        &["sparse-worker-b-noturn"],
        "worker-b parity",
    );
    assert_eq!(worker_b[0].identity.worker_id.as_deref(), Some("worker-b"));
    let workerless = assert_turn(
        HistoryRead::Worker(None),
        &["sparse-workerless-old", "sparse-workerless-turn"],
        "workerless parity",
    );
    assert!(
        workerless
            .iter()
            .all(|row| row.identity.worker_id.is_none()),
        "workerless scope must not leak worker-bound rows"
    );

    let (session_page, session_work) =
        query_core(&fixture.compact, &scoped, CoreOptions::default(), None)
            .expect("session sparse page work");
    assert_eq!(
        session_page
            .observations
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["sparse-worker-a-turn", "sparse-worker-b-noturn"]
    );
    assert!(session_page.has_more);
    bounded_source_work(&session_work, "session");
    assert_eq!(session_work.selection_rows_fetched, READ_LIMIT);
    assert_eq!(session_work.decoded_rows, PAGE_LIMIT);
    assert_eq!(session_work.returned_rows, PAGE_LIMIT);

    let turn_options = CoreOptions {
        turn_id: Some("turn-sparse"),
        worker_filter: None,
        host_history: false,
    };
    let (turn_page, turn_work) =
        query_core(&fixture.compact, &scoped, turn_options, None).expect("turn sparse page work");
    assert_eq!(turn_page.observations.len(), 2);
    assert!(!turn_page.has_more);
    bounded_source_work(&turn_work, "turn");
    assert_eq!(turn_work.selection_rows_fetched, 2);
    assert_eq!(turn_work.decoded_rows, 2);
    assert_eq!(turn_work.returned_rows, 2);

    let worker_turn_options = CoreOptions {
        turn_id: Some("turn-sparse"),
        worker_filter: Some(Some("worker-a")),
        host_history: false,
    };
    let (worker_turn_page, worker_turn_work) =
        query_core(&fixture.compact, &scoped, worker_turn_options, None)
            .expect("worker turn page work");
    assert_eq!(worker_turn_page.observations.len(), 1);
    assert_eq!(
        worker_turn_page.observations[0].event_id,
        "sparse-worker-a-turn"
    );
    assert!(!worker_turn_page.has_more);
    bounded_source_work(&worker_turn_work, "worker-turn");
    assert_eq!(worker_turn_work.selection_rows_fetched, 1);
    assert_eq!(worker_turn_work.decoded_rows, 1);
    assert_eq!(worker_turn_work.returned_rows, 1);

    let workerless_turn_options = CoreOptions {
        turn_id: Some("turn-sparse"),
        worker_filter: Some(None),
        host_history: false,
    };
    let (workerless_turn_page, workerless_turn_work) =
        query_core(&fixture.compact, &scoped, workerless_turn_options, None)
            .expect("workerless turn page work");
    assert_eq!(workerless_turn_page.observations.len(), 1);
    assert_eq!(
        workerless_turn_page.observations[0].event_id,
        "sparse-workerless-turn"
    );
    assert!(
        workerless_turn_page.observations[0]
            .identity
            .worker_id
            .is_none()
    );
    assert!(!workerless_turn_page.has_more);
    bounded_source_work(&workerless_turn_work, "workerless-turn");
    assert_eq!(workerless_turn_work.selection_rows_fetched, 1);
    assert_eq!(workerless_turn_work.decoded_rows, 1);
    assert_eq!(workerless_turn_work.returned_rows, 1);

    let workerless_options = CoreOptions {
        turn_id: None,
        worker_filter: Some(None),
        host_history: false,
    };
    let (workerless_page, workerless_work) =
        query_core(&fixture.compact, &scoped, workerless_options, None)
            .expect("workerless page work");
    assert_eq!(
        workerless_page
            .observations
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["sparse-workerless-old", "sparse-workerless-turn"]
    );
    assert!(
        workerless_page
            .observations
            .iter()
            .all(|row| row.identity.worker_id.is_none())
    );
    assert!(!workerless_page.has_more);
    bounded_source_work(&workerless_work, "workerless");
    assert_eq!(workerless_work.selection_rows_fetched, 2);
    assert_eq!(workerless_work.decoded_rows, 2);
    assert_eq!(workerless_work.returned_rows, 2);

    let worker_options = CoreOptions {
        turn_id: None,
        worker_filter: Some(Some("worker-a")),
        host_history: false,
    };
    let (worker_page, worker_work) =
        query_core(&fixture.compact, &scoped, worker_options, None).expect("worker page work");
    assert_eq!(worker_page.observations.len(), 1);
    assert_eq!(worker_page.observations[0].event_id, "sparse-worker-a-turn");
    bounded_source_work(&worker_work, "worker");
    assert_eq!(worker_work.selection_rows_fetched, 1);
    assert_eq!(worker_work.decoded_rows, 1);
    assert_eq!(worker_work.returned_rows, 1);

    let (denied_page, denied_work) = query_core(
        &fixture.compact,
        &scoped,
        CoreOptions::default(),
        Some(&allowed_beta),
    )
    .expect("unauthorized session scope");
    assert!(denied_page.observations.is_empty());
    assert_eq!(denied_work.source_lookups, 0);
    assert_eq!(denied_work.source_metadata_rows, 0);
    assert_eq!(denied_work.session_lookups, 0);
    assert_eq!(denied_work.head_seeks, 0);
    assert_eq!(denied_work.selection_rows_fetched, 0);

    let (global_page, global_work) =
        query_core(&fixture.compact, &global, CoreOptions::default(), None)
            .expect("global session-only page work");
    assert_eq!(global_page.observations.len(), PAGE_LIMIT);
    assert!(global_page.has_more);
    assert_eq!(global_work.source_pages, 1);
    assert_eq!(global_work.source_lookups, 0);
    assert_eq!(global_work.source_metadata_rows, 2);
    assert_eq!(global_work.session_lookups, 2);
    assert_eq!(global_work.head_seeks, 2);
    assert!(global_work.next_seeks <= 2);
    assert!(global_work.selection_rows_fetched <= global_work.head_seeks + global_work.next_seeks);
    assert!(global_work.selection_rows_fetched <= 4);
    assert_eq!(global_work.decoded_rows, PAGE_LIMIT);
    assert_eq!(global_work.returned_rows, PAGE_LIMIT);

    let (allowed_page, allowed_work) = query_core(
        &fixture.compact,
        &global,
        CoreOptions::default(),
        Some(&allowed_alpha),
    )
    .expect("allowed global session-only page work");
    assert_eq!(allowed_page.observations.len(), PAGE_LIMIT);
    assert!(
        allowed_page
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == ALPHA)
    );
    assert_eq!(allowed_work.source_pages, 0);
    assert_eq!(allowed_work.source_lookups, 1);
    assert_eq!(allowed_work.source_metadata_rows, 1);
    assert_eq!(allowed_work.session_lookups, 1);
    assert_eq!(allowed_work.head_seeks, 1);
    assert_eq!(allowed_work.next_seeks, 2);
    assert_eq!(allowed_work.selection_rows_fetched, 3);
    assert_eq!(allowed_work.decoded_rows, PAGE_LIMIT);
    assert_eq!(allowed_work.returned_rows, PAGE_LIMIT);

    let (beta_allowed_page, beta_allowed_work) = query_core(
        &fixture.compact,
        &global,
        CoreOptions::default(),
        Some(&allowed_beta),
    )
    .expect("beta-only global session page work");
    assert_eq!(beta_allowed_page.observations.len(), 1);
    assert_eq!(
        beta_allowed_page.observations[0].event_id,
        "beta-sparse-worker-a-turn"
    );
    assert!(!beta_allowed_page.has_more);
    assert_eq!(beta_allowed_work.source_pages, 0);
    assert_eq!(beta_allowed_work.source_lookups, 1);
    assert_eq!(beta_allowed_work.source_metadata_rows, 1);
    assert_eq!(beta_allowed_work.session_lookups, 1);
    assert_eq!(beta_allowed_work.head_seeks, 1);
    assert_eq!(beta_allowed_work.next_seeks, 1);
    assert_eq!(beta_allowed_work.selection_rows_fetched, 1);

    let (empty_page, empty_work) = query_core(
        &fixture.compact,
        &global,
        CoreOptions::default(),
        Some(&allowed_empty),
    )
    .expect("empty authorization global session page");
    assert!(empty_page.observations.is_empty());
    assert_eq!(empty_work.source_pages, 0);
    assert_eq!(empty_work.source_lookups, 0);
    assert_eq!(empty_work.source_metadata_rows, 0);
    assert_eq!(empty_work.session_lookups, 0);
    assert_eq!(empty_work.head_seeks, 0);
    assert_eq!(empty_work.selection_rows_fetched, 0);

    println!(
        "v2_c07_session_index sparse=4 alphas={} betas={} max_stream_vm_steps={max_vm_steps} scoped={session_work:?} global={global_work:?} allowed={allowed_work:?}",
        1200usize, 300usize
    );
}

#[test]
fn v2_c07_work() {
    let scratch = Scratch::new("work");
    let mut connection = open_compact(&scratch.compact_db());
    let source_count = 70usize;
    let source_names: Vec<String> = (0..source_count)
        .map(|index| format!("fixture.c07-work-{index:03}"))
        .collect();
    for (index, source) in source_names.iter().enumerate() {
        let batch = ObservationBatch {
            request_id: format!("c07-work-request-{index}"),
            source_id: source.clone(),
            expected_cursor: None,
            next_cursor: format!("c07-work-cursor-{index}"),
            observations: vec![
                activity(
                    &format!("work-{index:03}-a"),
                    "work-session",
                    10_000 + index as u64,
                ),
                activity(
                    &format!("work-{index:03}-b"),
                    "work-session",
                    5_000 + index as u64,
                ),
            ],
        };
        v2_admission::admit_compact_batch(&mut connection, &batch).expect("admit work batch");
    }
    let query = ObservationQuery::latest(2);
    let (page, work) =
        query_core(&connection, &query, CoreOptions::default(), None).expect("bounded global page");
    assert_eq!(page.observations.len(), 2);
    assert!(page.has_more);
    assert_eq!(
        work.source_pages,
        source_count.div_ceil(v2_indexes::SOURCE_METADATA_PAGE_ROWS)
    );
    assert_eq!(work.source_lookups, 0);
    assert_eq!(work.source_metadata_rows, source_count);
    assert_eq!(work.head_seeks, source_count);
    assert!(work.next_seeks <= 2);
    assert_eq!(
        work.selection_rows_fetched,
        work.head_seeks + work.next_seeks
    );
    assert!(work.selection_rows_fetched <= source_count + 2);
    assert_eq!(work.decoded_rows, 2);
    assert_eq!(work.returned_rows, 2);
    assert!(work.peak_open_streams <= source_count);

    let allowed: BTreeSet<ExtensionId> = [
        source_names[0].as_str(),
        source_names[10].as_str(),
        source_names[69].as_str(),
    ]
    .into_iter()
    .map(|source| ExtensionId::parse(source).unwrap())
    .collect();
    let (allowed_page, allowed_work) =
        query_core(&connection, &query, CoreOptions::default(), Some(&allowed))
            .expect("bounded authorized page");
    assert_eq!(allowed_page.observations.len(), 2);
    assert!(
        allowed_page
            .observations
            .iter()
            .all(|row| allowed.contains(&row.harness_id))
    );
    assert_eq!(allowed_work.source_pages, 0);
    assert_eq!(allowed_work.source_lookups, 3);
    assert_eq!(allowed_work.source_metadata_rows, 3);
    assert_eq!(allowed_work.head_seeks, 3);
    assert!(allowed_work.next_seeks <= 2);
    assert!(allowed_work.selection_rows_fetched <= 5);
    assert_eq!(allowed_work.decoded_rows, 2);
    assert_eq!(allowed_work.returned_rows, 2);
    println!("v2_c07_work sources={source_count} global={work:?} allowed={allowed_work:?}");
}
