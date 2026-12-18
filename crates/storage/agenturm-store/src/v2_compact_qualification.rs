//! Candidate-bound A03 parity and A04 compact-admission fault controls.
//!
//! These tests use only synthetic stores. They exercise the compact fixture
//! through the real compact reader/admission path and never dispatch through
//! `Store` as a stand-in for compact behavior.

use crate::v2_admission;
use crate::v2_admission::test_faults::{self, FaultAction};
use crate::v2_candidate::SyntheticCandidateFixture;
use crate::v2_indexes;
use crate::v2_projections;
use crate::v2_receipts::{AdmissionOutcome, HistorySequence};
use crate::{
    CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind as StoredKind, Store,
    StoredObservation, StoredScope,
};
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{ExtensionId, ObservationQuery, TraceSpan, TraceStatus};
use rusqlite::{Connection, OptionalExtension};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DAY_NS: u64 = 86_400_000_000_000;
const SOURCE: &str = "fixture.c10-compact";
const SESSION: &str = "session-c10-compact";
const TRACE_CHILD_ENV: &str = "AGENTURM_C10_COMPACT_A04_CHILD";
const TRACE_DB_ENV: &str = "AGENTURM_C10_COMPACT_A04_DB";
const TRACE_BARRIER_ENV: &str = "AGENTURM_C10_COMPACT_A04_BARRIER";
const CHILD_TIMEOUT: Duration = Duration::from_secs(10);
const PRECOMMIT_TEST: &str =
    "v2_compact_qualification::v2_a04_compact_precommit_kill_preserves_checkpoint";
const POSTCOMMIT_TEST: &str =
    "v2_compact_qualification::v2_a04_compact_postcommit_kill_keeps_replayable_commit";

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

fn observation(
    event_id: &str,
    revision: u32,
    session_id: Option<&str>,
    observed_at_unix_ns: u64,
    kind: StoredKind,
) -> StoredObservation {
    let session_id = session_id.map(str::to_owned);
    StoredObservation {
        event_id: event_id.to_owned(),
        revision,
        identity: ObservationIdentity {
            scope: if session_id.is_some() {
                StoredScope::Session
            } else {
                StoredScope::Source
            },
            session_id,
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind,
    }
}

fn batch(
    request_id: &str,
    source_id: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch {
        request_id: request_id.to_owned(),
        source_id: source_id.to_owned(),
        expected_cursor: expected_cursor.map(str::to_owned),
        next_cursor: next_cursor.to_owned(),
        observations,
    }
}

fn activity(category: &str) -> StoredKind {
    StoredKind::Activity {
        category: category.to_owned(),
    }
}

#[test]
fn v2_a03_compact_observation_snapshots_match_v1() {
    let mut v1 = Store::open(":memory:").expect("open in-memory V1 reference");
    let mut compact = SyntheticCandidateFixture::create().expect("create compact candidate");

    let first = batch(
        "c10-a03-first",
        SOURCE,
        None,
        "c10-a03-cursor-1",
        vec![
            observation("shared-event", 0, Some(SESSION), 100, activity("initial")),
            observation("session-event", 0, Some(SESSION), 110, activity("session")),
        ],
    );
    assert_eq!(
        v1.commit_batch(&first).expect("admit V1 first batch"),
        CommitOutcome::Committed { inserted: 2 }
    );
    assert!(matches!(
        compact
            .admit_batch(&first)
            .expect("admit compact first batch"),
        AdmissionOutcome::Committed { inserted: 2, .. }
    ));

    let v1_before = v1
        .query_observations(&ObservationQuery::latest(10))
        .expect("read V1 initial snapshot");
    let compact_before = compact
        .query_observations(&ObservationQuery::latest(10))
        .expect("read compact initial snapshot");
    assert_eq!(compact_before.observations, v1_before.observations);
    assert_eq!(compact_before.has_more, v1_before.has_more);

    let correction = batch(
        "c10-a03-correction",
        SOURCE,
        Some("c10-a03-cursor-1"),
        "c10-a03-cursor-2",
        vec![observation(
            "shared-event",
            1,
            Some(SESSION),
            120,
            activity("corrected"),
        )],
    );
    assert_eq!(
        v1.commit_batch(&correction)
            .expect("admit V1 correction batch"),
        CommitOutcome::Committed { inserted: 1 }
    );
    assert!(matches!(
        compact
            .admit_batch(&correction)
            .expect("admit compact correction batch"),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));

    let v1_old = v1
        .query_observations(&ObservationQuery {
            snapshot_id: Some(v1_before.snapshot_id),
            ..ObservationQuery::latest(10)
        })
        .expect("read V1 pinned snapshot");
    let compact_old = compact
        .query_observations(&ObservationQuery {
            snapshot_id: Some(compact_before.snapshot_id),
            ..ObservationQuery::latest(10)
        })
        .expect("read compact pinned snapshot");
    assert_eq!(compact_old.observations, v1_old.observations);

    let v1_current = v1
        .query_observations(&ObservationQuery::latest(10))
        .expect("read current V1 snapshot");
    let compact_current = compact
        .query_observations(&ObservationQuery::latest(10))
        .expect("read current compact snapshot");
    assert_eq!(compact_current.observations, v1_current.observations);
    assert_eq!(compact_current.has_more, v1_current.has_more);
    assert!(
        compact_current
            .observations
            .iter()
            .any(|row| row.event_id == "shared-event" && row.revision == 1)
    );
}

#[test]
fn v2_a03_compact_trace_overflow_matches_v1_partial_coverage() {
    let mut v1 = Store::open(":memory:").expect("open in-memory V1 reference");
    let mut compact = SyntheticCandidateFixture::create().expect("create compact candidate");
    let trace_id = "a".repeat(32);
    let observations = (0..1_100usize)
        .map(|index| {
            let span_id = format!("{:016x}", index + 1);
            observation(
                &format!("otlp:{trace_id}:{span_id}"),
                0,
                Some("trace-overflow-session"),
                10 * DAY_NS + index as u64 + 1,
                StoredKind::TraceSpan(TraceSpan {
                    trace_id: trace_id.clone(),
                    span_id,
                    parent_span_id: None,
                    target_source_id: None,
                    target_operation_id: None,
                    started_at_unix_ns: 10 * DAY_NS + index as u64,
                    status: TraceStatus::Ok,
                }),
            )
        })
        .collect();
    let trace_batch = batch(
        "c10-a03-trace-overflow",
        "otlp.c10-overflow",
        None,
        "c10-a03-trace-cursor",
        observations,
    );
    assert!(matches!(
        v1.commit_batch(&trace_batch)
            .expect("admit V1 synthetic trace"),
        CommitOutcome::Committed { .. }
    ));
    assert!(matches!(
        compact
            .admit_batch(&trace_batch)
            .expect("admit compact synthetic trace"),
        AdmissionOutcome::Committed { .. }
    ));

    let query = UsageHistoryQuery {
        source_id: Some(ExtensionId::parse("otlp.c10-overflow").unwrap()),
        session_id: Some("trace-overflow-session".to_owned()),
        snapshot_id: None,
        end_unix_ns: 11 * DAY_NS,
    };
    let v1_page = v1
        .query_usage_history(&query, None)
        .expect("read V1 bounded trace usage");
    let compact_page = compact
        .query_usage_history(&query, None)
        .expect("read compact bounded trace usage");

    // Compare the actual projection payloads before deriving the evidence
    // marker. A hard-coded marker cannot turn a divergent result into parity.
    assert_eq!(
        compact_page, v1_page,
        "compact trace overflow must match V1"
    );
    let v1_coverage = if v1_page.scan_limited {
        "partial"
    } else {
        "complete"
    };
    let compact_coverage = if compact_page.scan_limited {
        "partial"
    } else {
        "complete"
    };
    assert_eq!(v1_coverage, "partial");
    assert_eq!(compact_coverage, v1_coverage);
    println!("C10_TRACE_OVERFLOW v1={v1_coverage} compact={compact_coverage}");
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let root = Path::new("/tmp/opencode/agenturm-v2-c10-compact-tests")
            .join(format!("{label}-{}-{stamp}-{sequence}", std::process::id()));
        fs::create_dir_all(root.parent().expect("scratch parent"))
            .expect("create compact synthetic temp root");
        fs::create_dir(&root).expect("create isolated compact synthetic scratch");
        Self(root)
    }

    fn db(&self) -> PathBuf {
        self.0.join("compact.sqlite")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_compact_connection(path: &Path) -> Connection {
    let connection = Connection::open(path).expect("open compact synthetic SQLite database");
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .expect("enable compact synthetic WAL");
    connection
        .pragma_update(None, "synchronous", "FULL")
        .expect("enable durable compact synthetic commits");
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .expect("enable compact synthetic foreign keys");
    connection
}

fn initialize_compact_database(path: &Path) {
    let connection = open_compact_connection(path);
    v2_admission::create_schema(&connection).expect("create real compact admission schema");
    v2_admission::validate_schema(&connection).expect("validate compact admission schema");
    v2_indexes::install_indexes(&connection).expect("install compact admission indexes");
    v2_indexes::validate_indexes(&connection).expect("validate compact admission indexes");
    v2_projections::install_projection_schema(&connection)
        .expect("install compact auxiliary schema");
    crate::initialize_history_identity(&connection).expect("initialize compact history identity");
}

fn seed_batch() -> ObservationBatch {
    batch(
        "c10-a04-seed",
        SOURCE,
        None,
        "c10-a04-cursor-1",
        vec![observation(
            "c10-a04-seed-event",
            0,
            Some(SESSION),
            1,
            activity("seed"),
        )],
    )
}

fn update_batch() -> ObservationBatch {
    batch(
        "c10-a04-update",
        SOURCE,
        Some("c10-a04-cursor-1"),
        "c10-a04-cursor-2",
        vec![observation(
            "c10-a04-update-event",
            0,
            Some(SESSION),
            2,
            activity("update"),
        )],
    )
}

fn seed_compact_database(path: &Path) {
    initialize_compact_database(path);
    let mut connection = open_compact_connection(path);
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &seed_batch())
            .expect("commit compact seed"),
        AdmissionOutcome::Committed { inserted: 1, .. }
    ));
}

struct BarrierServer {
    listener: TcpListener,
    address: SocketAddr,
}

impl BarrierServer {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind compact A04 barrier");
        listener
            .set_nonblocking(true)
            .expect("set compact A04 barrier nonblocking");
        let address = listener.local_addr().expect("read compact A04 address");
        Self { listener, address }
    }

    fn address(&self) -> String {
        self.address.to_string()
    }

    fn accept_phase(&self, child: &mut Child) -> Result<(TcpStream, String), String> {
        let deadline = Instant::now() + CHILD_TIMEOUT;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(CHILD_TIMEOUT))
                        .map_err(|error| format!("compact barrier read timeout: {error}"))?;
                    let mut line = String::new();
                    BufReader::new(&stream)
                        .read_line(&mut line)
                        .map_err(|error| format!("read compact barrier phase: {error}"))?;
                    let phase = line.trim().to_owned();
                    if phase.is_empty() {
                        return Err("compact child closed the barrier without a phase".to_owned());
                    }
                    return Ok((stream, phase));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|error| format!("wait for compact child: {error}"))?
                    {
                        return Err(format!("compact child exited before its barrier: {status}"));
                    }
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for compact admission barrier".to_owned());
                    }
                    std::thread::yield_now();
                }
                Err(error) => return Err(format!("accept compact barrier: {error}")),
            }
        }
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn spawn(test_name: &str, database: &Path, barrier: &str, phase: &str) -> Self {
        let child = Command::new(std::env::current_exe().expect("current test executable"))
            .args(["--exact", test_name, "--nocapture"])
            .env(TRACE_CHILD_ENV, phase)
            .env(TRACE_DB_ENV, database)
            .env(TRACE_BARRIER_ENV, barrier)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn compact A04 child");
        Self {
            child,
            reaped: false,
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    fn kill_and_wait(&mut self) -> ExitStatus {
        let _ = self.child.kill();
        let status = self.child.wait().expect("reap killed compact A04 child");
        self.reaped = true;
        status
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn run_child_admission_if_requested(expected_phase: &str) -> bool {
    let Ok(phase) = std::env::var(TRACE_CHILD_ENV) else {
        return false;
    };
    assert_eq!(phase, expected_phase);
    let database = PathBuf::from(std::env::var_os(TRACE_DB_ENV).expect("compact child database"));
    let barrier = std::env::var(TRACE_BARRIER_ENV).expect("compact child barrier");
    let mut connection = open_compact_connection(&database);
    let action = FaultAction::Pause(barrier);
    let _fault = if expected_phase == "precommit" {
        test_faults::with_faults(action, FaultAction::None)
    } else {
        test_faults::with_faults(FaultAction::None, action)
    };
    v2_admission::admit_compact_batch(&mut connection, &update_batch())
        .expect("child compact admission completes after barrier release");
    true
}

fn table_count(connection: &Connection, sql: &str) -> i64 {
    connection
        .query_row(sql, [], |row| row.get(0))
        .expect("read compact crash-state count")
}

fn receipt_count(connection: &Connection, request_id: &str) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_ingest_receipts WHERE request_id = ?1",
            [request_id],
            |row| row.get(0),
        )
        .expect("read compact receipt count")
}

fn source_cursor(connection: &Connection) -> Option<String> {
    connection
        .query_row(
            "SELECT cursor FROM agenturm_source_state WHERE source_id = ?1",
            [SOURCE],
            |row| row.get(0),
        )
        .optional()
        .expect("read compact source checkpoint")
}

fn verify_seed_only(path: &Path) {
    let connection = open_compact_connection(path);
    assert_eq!(
        table_count(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        1,
        "the killed precommit must leave only the durable seed row"
    );
    assert_eq!(
        source_cursor(&connection).as_deref(),
        Some("c10-a04-cursor-1")
    );
    assert_eq!(
        receipt_count(&connection, "c10-a04-update"),
        0,
        "the killed precommit must not publish the update receipt"
    );
}

fn kill_at_admission_barrier(test_name: &str, phase: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(phase);
    let database = scratch.db();
    seed_compact_database(&database);
    let server = BarrierServer::new();
    let mut child = ChildGuard::spawn(test_name, &database, &server.address(), phase);
    let (_stream, observed_phase) = server
        .accept_phase(child.child_mut())
        .unwrap_or_else(|error| panic!("compact {phase} barrier: {error}"));
    assert_eq!(observed_phase, phase);
    assert!(
        !child.kill_and_wait().success(),
        "child must be killed while compact admission is paused"
    );
    (scratch, database)
}

#[test]
fn v2_a04_compact_precommit_kill_preserves_checkpoint() {
    if run_child_admission_if_requested("precommit") {
        return;
    }
    let (_scratch, database) = kill_at_admission_barrier(PRECOMMIT_TEST, "precommit");
    verify_seed_only(&database);
}

#[test]
fn v2_a04_compact_postcommit_kill_keeps_replayable_commit() {
    if run_child_admission_if_requested("postcommit") {
        return;
    }
    let (_scratch, database) = kill_at_admission_barrier(POSTCOMMIT_TEST, "postcommit");
    let mut connection = open_compact_connection(&database);
    assert_eq!(
        table_count(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        2,
        "the killed postcommit must retain the update rows"
    );
    assert_eq!(
        source_cursor(&connection).as_deref(),
        Some("c10-a04-cursor-2")
    );
    assert_eq!(
        receipt_count(&connection, "c10-a04-update"),
        1,
        "the update receipt must be durable with its observations"
    );
    let committed_sequence: i64 = connection
        .query_row(
            "SELECT sequence FROM agenturm_history_batches WHERE request_id = ?1",
            ["c10-a04-update"],
            |row| row.get(0),
        )
        .expect("read committed compact sequence");
    assert!(matches!(
        v2_admission::admit_compact_batch(&mut connection, &update_batch())
            .expect("replay committed compact request after restart"),
        AdmissionOutcome::Replay { sequence }
            if sequence == HistorySequence::new(committed_sequence).expect("positive sequence")
    ));
    assert_eq!(
        table_count(&connection, "SELECT COUNT(*) FROM agenturm_observations"),
        2,
        "replay after restart must not duplicate compact observations"
    );
}

#[test]
fn v2_a04_compact_failed_admission_rolls_back_rows_receipt_and_cursor() {
    let scratch = Scratch::new("rollback");
    let database = scratch.db();
    seed_compact_database(&database);
    let mut connection = open_compact_connection(&database);
    let fault = test_faults::with_faults(FaultAction::Fail, FaultAction::None);
    let outcome = v2_admission::admit_compact_batch(&mut connection, &update_batch());
    drop(fault);
    assert!(
        outcome.is_err(),
        "injected compact precommit failure must fail"
    );
    drop(connection);
    verify_seed_only(&database);
}
