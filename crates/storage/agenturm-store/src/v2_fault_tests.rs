//! Deterministic crash and writer-race harness for storage V2 qualification.
//!
//! Every store lives in a private synthetic temporary directory. Commit
//! barriers synchronize reader, writer and controller over loopback TCP with
//! finite timeouts; no test races a wall-clock sleep or exhausts real disk.

use super::*;
use rusqlite::OptionalExtension;
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SOURCE: &str = "harness.fixture";
const TIMEOUT: Duration = Duration::from_secs(10);
const CHILD_ENV: &str = "AGENTURM_V2_A04_CHILD";
const CHILD_DB: &str = "AGENTURM_V2_A04_DB";
const CHILD_BARRIER: &str = "AGENTURM_V2_A04_BARRIER";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
static TEST_SERIAL: Mutex<()> = Mutex::new(());

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("agenturm-v2-a04-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("history.sqlite")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug, Default)]
enum FaultAction {
    #[default]
    None,
    Fail,
    Pause(String),
}

#[derive(Clone, Debug, Default)]
struct FaultPlan {
    before: FaultAction,
    after: FaultAction,
}

thread_local! {
    static FAULT_PLAN: RefCell<FaultPlan> = RefCell::new(FaultPlan::default());
}

struct FaultGuard;

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAULT_PLAN.with(|plan| *plan.borrow_mut() = FaultPlan::default());
    }
}

fn with_faults(before: FaultAction, after: FaultAction) -> FaultGuard {
    FAULT_PLAN.with(|plan| {
        *plan.borrow_mut() = FaultPlan { before, after };
    });
    FaultGuard
}

fn barrier_exchange(address: &str, phase: &str) -> Result<()> {
    let mut stream = TcpStream::connect(address).map_err(StoreError::WriterLease)?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .map_err(StoreError::WriterLease)?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .map_err(StoreError::WriterLease)?;
    stream
        .write_all(format!("{phase}\n").as_bytes())
        .map_err(StoreError::WriterLease)?;
    stream.flush().map_err(StoreError::WriterLease)?;
    let mut response = String::new();
    BufReader::new(&mut stream)
        .read_line(&mut response)
        .map_err(StoreError::WriterLease)?;
    if response.trim() == "release" {
        Ok(())
    } else {
        Err(StoreError::InjectedFailure)
    }
}

/// Test-only barrier called inside the admission transaction after all rows,
/// receipt, cursor and maintenance writes are staged, before COMMIT.
pub(crate) fn v2_a04_before_commit() -> Result<()> {
    let action = FAULT_PLAN.with(|plan| plan.borrow().before.clone());
    match action {
        FaultAction::None => Ok(()),
        FaultAction::Fail => Err(StoreError::InjectedFailure),
        FaultAction::Pause(address) => barrier_exchange(&address, "precommit"),
    }
}

/// Test-only barrier called after COMMIT returned durably, before the caller
/// receives the commit outcome.
pub(crate) fn v2_a04_after_commit() -> Result<()> {
    let action = FAULT_PLAN.with(|plan| plan.borrow().after.clone());
    match action {
        FaultAction::None => Ok(()),
        FaultAction::Fail => Err(StoreError::InjectedFailure),
        FaultAction::Pause(address) => barrier_exchange(&address, "postcommit"),
    }
}

struct BarrierServer {
    listener: TcpListener,
    addr: SocketAddr,
}

impl BarrierServer {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        Self { listener, addr }
    }

    fn address(&self) -> String {
        self.addr.to_string()
    }

    fn accept_phase(
        &self,
        child: &mut Child,
        timeout: Duration,
    ) -> std::result::Result<(TcpStream, String), String> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .map_err(|error| format!("barrier stream: {error}"))?;
                    stream
                        .set_read_timeout(Some(timeout))
                        .map_err(|error| format!("barrier read timeout: {error}"))?;
                    stream
                        .set_write_timeout(Some(timeout))
                        .map_err(|error| format!("barrier write timeout: {error}"))?;
                    let mut line = String::new();
                    BufReader::new(&stream)
                        .read_line(&mut line)
                        .map_err(|error| format!("barrier read: {error}"))?;
                    let phase = line.trim().to_owned();
                    if phase.is_empty() {
                        return Err(format!(
                            "child closed the barrier without a phase: {line:?}"
                        ));
                    }
                    return Ok((stream, phase));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|error| format!("child wait: {error}"))?
                    {
                        return Err(format!("child exited before reaching barrier: {status}"));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out after {timeout:?} waiting for commit barrier"
                        ));
                    }
                    std::thread::yield_now();
                }
                Err(error) => return Err(format!("barrier accept failed: {error}")),
            }
        }
    }
}

fn release_barrier(stream: &mut TcpStream) {
    stream.write_all(b"release\n").unwrap();
    stream.flush().unwrap();
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn spawn(test_name: &str, envs: &[(&str, String)]) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            &format!("v2_fault_tests::{test_name}"),
            "--nocapture",
        ]);
        command.stdout(Stdio::null());
        command.stderr(Stdio::inherit());
        for (key, value) in envs {
            command.env(key, value);
        }
        Self {
            child: command.spawn().unwrap(),
            reaped: false,
        }
    }

    fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    fn wait(&mut self) -> ExitStatus {
        let status = wait_child(&mut self.child, TIMEOUT);
        self.reaped = true;
        status
    }

    fn kill_and_wait(&mut self) -> ExitStatus {
        let _ = self.child.kill();
        self.wait()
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

fn wait_child(child: &mut Child, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child process did not exit within {timeout:?}");
        }
        std::thread::yield_now();
    }
}

fn observation(event_id: &str, session_id: &str, timestamp: u64) -> StoredObservation {
    StoredObservation {
        event_id: event_id.into(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.into()),
            worker_id: Some("worker-1".into()),
            turn_id: Some("turn-1".into()),
            operation_id: Some("operation-1".into()),
        },
        observed_at_unix_ns: timestamp,
        kind: ObservationKind::Activity {
            category: "work".into(),
        },
    }
}

fn deterministic_batch(
    expected_cursor: Option<&str>,
    next_cursor: &str,
    observations: Vec<StoredObservation>,
) -> ObservationBatch {
    ObservationBatch::new_deterministic(
        SOURCE,
        expected_cursor.map(str::to_owned),
        next_cursor,
        observations,
    )
    .unwrap()
}

fn seed_batch() -> ObservationBatch {
    deterministic_batch(
        None,
        "cursor-1",
        vec![observation("v2-a04-seed", "session-a04", 1)],
    )
}

fn update_batch() -> ObservationBatch {
    let observations = (0..128)
        .map(|index| {
            observation(
                &format!("v2-a04-update-{index:03}-{}", "x".repeat(180)),
                "session-a04",
                100 + index,
            )
        })
        .collect();
    deterministic_batch(Some("cursor-1"), "cursor-2", observations)
}

fn maintenance_batch() -> ObservationBatch {
    let observations = (0..400)
        .map(|index| {
            let session = format!("maintenance-session-{:03}", index / 4);
            observation(
                &format!("maintenance-event-{index:04}"),
                &session,
                1_000 + index,
            )
        })
        .collect();
    deterministic_batch(None, "maintenance-cursor-1", observations)
}

fn table_count(connection: &Connection, table: &str, request_id: &str) -> usize {
    connection
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE request_id = ?1"),
            [request_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn total_count(connection: &Connection, table: &str) -> usize {
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn session_summaries(connection: &Connection) -> Vec<(String, String, i64, i64, i64)> {
    let mut statement = connection
        .prepare(
            "SELECT source_id, session_id, last_activity_unix_ns, observation_count,
                    latest_sequence
             FROM agenturm_session_summaries ORDER BY source_id, session_id",
        )
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap();
    rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

#[derive(Debug, Eq, PartialEq)]
struct StoreFingerprint {
    observations: Vec<(String, StoredObservation)>,
    cursor: Option<String>,
    update_receipts: usize,
    update_batches: usize,
    total_receipts: usize,
    total_batches: usize,
    summaries: Vec<(String, String, i64, i64, i64)>,
}

impl StoreFingerprint {
    fn capture(store: &Store, request_id: Option<&str>) -> Self {
        let (update_receipts, update_batches) = match request_id {
            Some(request_id) => (
                table_count(&store.connection, "agenturm_ingest_receipts", request_id),
                table_count(&store.connection, "agenturm_history_batches", request_id),
            ),
            None => (0, 0),
        };
        Self {
            observations: store.observations().unwrap(),
            cursor: store.source_cursor(SOURCE).unwrap(),
            update_receipts,
            update_batches,
            total_receipts: total_count(&store.connection, "agenturm_ingest_receipts"),
            total_batches: total_count(&store.connection, "agenturm_history_batches"),
            summaries: session_summaries(&store.connection),
        }
    }
}

fn seed_store(path: &Path, observed_request_id: &str) -> StoreFingerprint {
    let mut store = open_collector_when_available(path);
    assert_eq!(
        store.commit_batch(&seed_batch()).unwrap(),
        CommitOutcome::Committed { inserted: 1 }
    );
    let fingerprint = StoreFingerprint::capture(&store, Some(observed_request_id));
    drop(store);
    fingerprint
}

fn control_fingerprint(batches: &[ObservationBatch]) -> StoreFingerprint {
    let dir = TempDir::new("control");
    let mut store = open_collector_when_available(&dir.db());
    for batch in batches {
        assert_eq!(
            store.commit_batch(batch).unwrap(),
            CommitOutcome::Committed {
                inserted: batch.observations.len()
            }
        );
    }
    let fingerprint = StoreFingerprint::capture(
        &store,
        batches.last().map(|batch| batch.request_id.as_str()),
    );
    drop(store);
    fingerprint
}

fn open_collector_when_available(path: &Path) -> Store {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match Store::open_collector(path) {
            Ok(store) => return store,
            Err(StoreError::WriterLease(error))
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("open collector {}: {error}", path.display()),
        }
    }
}

#[cfg(unix)]
#[test]
fn v2_a04_precommit_kill_preserves_checkpoint_without_partial_rows() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    use std::os::unix::process::ExitStatusExt;

    let seed = seed_batch();
    let update = update_batch();
    if std::env::var_os(CHILD_ENV).is_some() {
        let database = PathBuf::from(std::env::var_os(CHILD_DB).expect("child database"));
        let address = std::env::var(CHILD_BARRIER).expect("child barrier");
        let mut store = open_collector_when_available(&database);
        store
            .connection
            .pragma_update(None, "cache_size", 4)
            .unwrap();
        let _guard = with_faults(FaultAction::Pause(address), FaultAction::None);
        assert_eq!(
            store.commit_batch(&update).unwrap(),
            CommitOutcome::Committed {
                inserted: update.observations.len()
            }
        );
        return;
    }

    let dir = TempDir::new("precommit");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);
    assert_eq!(seeded.cursor.as_deref(), Some("cursor-1"));
    assert_eq!(seeded.update_receipts, 0);
    assert_eq!(seeded.update_batches, 0);

    let server = BarrierServer::new();
    let mut child = ChildGuard::spawn(
        "v2_a04_precommit_kill_preserves_checkpoint_without_partial_rows",
        &[
            (CHILD_ENV, "precommit".into()),
            (CHILD_DB, db.to_string_lossy().into_owned()),
            (CHILD_BARRIER, server.address()),
        ],
    );
    let (stream, phase) = server
        .accept_phase(child.child_mut(), TIMEOUT)
        .expect("precommit barrier");
    assert_eq!(phase, "precommit");
    let wal_bytes = fs::metadata(format!("{}-wal", db.display()))
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    let status = child.kill_and_wait();
    drop(stream);
    assert_eq!(status.signal(), Some(9));
    assert!(
        wal_bytes > 32,
        "uncommitted pages must spill to WAL before kill, got {wal_bytes} bytes"
    );

    let recovered = StoreFingerprint::capture(
        &Store::open_read_only(&db).unwrap(),
        Some(&update.request_id),
    );
    assert_eq!(recovered, seeded);
    assert_eq!(recovered.cursor.as_deref(), Some("cursor-1"));
    assert_eq!(recovered.update_receipts, 0);
    assert_eq!(recovered.update_batches, 0);

    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(
        control, seeded,
        "control must advance beyond the crashed pre-commit state"
    );
    let mut reopened = open_collector_when_available(&db);
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Committed {
            inserted: update.observations.len()
        }
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
}

#[cfg(unix)]
#[test]
fn v2_a04_postcommit_kill_replays_exactly_once() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    use std::os::unix::process::ExitStatusExt;

    let seed = seed_batch();
    let update = update_batch();
    if std::env::var_os(CHILD_ENV).is_some() {
        let database = PathBuf::from(std::env::var_os(CHILD_DB).expect("child database"));
        let address = std::env::var(CHILD_BARRIER).expect("child barrier");
        let mut store = open_collector_when_available(&database);
        store
            .connection
            .pragma_update(None, "cache_size", 4)
            .unwrap();
        let _guard = with_faults(FaultAction::None, FaultAction::Pause(address));
        assert_eq!(
            store.commit_batch(&update).unwrap(),
            CommitOutcome::Committed {
                inserted: update.observations.len()
            }
        );
        return;
    }

    let dir = TempDir::new("postcommit");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);
    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(control, seeded);
    assert_eq!(control.cursor.as_deref(), Some("cursor-2"));
    assert_eq!(control.update_receipts, 1);
    assert_eq!(control.update_batches, 1);

    let server = BarrierServer::new();
    let mut child = ChildGuard::spawn(
        "v2_a04_postcommit_kill_replays_exactly_once",
        &[
            (CHILD_ENV, "postcommit".into()),
            (CHILD_DB, db.to_string_lossy().into_owned()),
            (CHILD_BARRIER, server.address()),
        ],
    );
    let (stream, phase) = server
        .accept_phase(child.child_mut(), TIMEOUT)
        .expect("postcommit barrier");
    assert_eq!(phase, "postcommit");
    let status = child.kill_and_wait();
    drop(stream);
    assert_eq!(status.signal(), Some(9));

    let mut reopened = open_collector_when_available(&db);
    let committed = StoreFingerprint::capture(&reopened, Some(&update.request_id));
    assert_eq!(committed, control);
    assert_eq!(committed.update_receipts, 1);
    assert_eq!(committed.update_batches, 1);
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Replay
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
}

#[test]
fn v2_a04_failed_commit_rolls_back_cursor_receipt_and_rows() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let seed = seed_batch();
    let update = update_batch();
    let dir = TempDir::new("failed-commit");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);

    let mut store = open_collector_when_available(&db);
    {
        let _guard = with_faults(FaultAction::Fail, FaultAction::None);
        assert!(matches!(
            store.commit_batch(&update),
            Err(StoreError::InjectedFailure)
        ));
    }
    let failed = StoreFingerprint::capture(&store, Some(&update.request_id));
    assert_eq!(failed, seeded);
    assert_eq!(failed.cursor.as_deref(), Some("cursor-1"));
    assert_eq!(failed.update_receipts, 0);
    assert_eq!(failed.update_batches, 0);
    drop(store);

    let mut reopened = open_collector_when_available(&db);
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        seeded
    );
    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(control, seeded);
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Committed {
            inserted: update.observations.len()
        }
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
}

#[test]
fn v2_a04_full_failed_write_advances_neither_cursor_nor_receipt() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let seed = seed_batch();
    let update = update_batch();
    let dir = TempDir::new("full");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);

    let mut store = open_collector_when_available(&db);
    let original_max_pages: i64 = store
        .connection
        .pragma_query_value(None, "max_page_count", |row| row.get(0))
        .unwrap();
    let current_pages: i64 = store
        .connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .unwrap();
    store
        .connection
        .pragma_update(None, "max_page_count", current_pages)
        .unwrap();
    let result = store.commit_batch(&update);
    assert!(
        matches!(
            result,
            Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
                if error.code == rusqlite::ErrorCode::DiskFull
        ),
        "expected synthetic SQLITE_FULL, got {result:?}"
    );
    let failed = StoreFingerprint::capture(&store, Some(&update.request_id));
    assert_eq!(failed, seeded);
    assert_eq!(failed.cursor.as_deref(), Some("cursor-1"));
    assert_eq!(failed.update_receipts, 0);
    assert_eq!(failed.update_batches, 0);
    store
        .connection
        .pragma_update(None, "max_page_count", original_max_pages)
        .unwrap();
    drop(store);

    let mut reopened = open_collector_when_available(&db);
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        seeded
    );
    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(control, seeded);
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Committed {
            inserted: update.observations.len()
        }
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
}

#[cfg(unix)]
#[test]
fn v2_a04_reader_sees_consistent_old_or_new_snapshot() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let seed = seed_batch();
    let update = update_batch();
    if std::env::var_os(CHILD_ENV).is_some() {
        let database = PathBuf::from(std::env::var_os(CHILD_DB).expect("child database"));
        let address = std::env::var(CHILD_BARRIER).expect("child barrier");
        let mut store = open_collector_when_available(&database);
        let _guard = with_faults(
            FaultAction::Pause(address.clone()),
            FaultAction::Pause(address),
        );
        assert_eq!(
            store.commit_batch(&update).unwrap(),
            CommitOutcome::Committed {
                inserted: update.observations.len()
            }
        );
        return;
    }

    let dir = TempDir::new("reader");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);
    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(control, seeded);
    let reader = Store::open_read_only(&db).unwrap();

    let server = BarrierServer::new();
    let mut child = ChildGuard::spawn(
        "v2_a04_reader_sees_consistent_old_or_new_snapshot",
        &[
            (CHILD_ENV, "reader".into()),
            (CHILD_DB, db.to_string_lossy().into_owned()),
            (CHILD_BARRIER, server.address()),
        ],
    );
    let (mut pre_stream, phase) = server
        .accept_phase(child.child_mut(), TIMEOUT)
        .expect("precommit barrier");
    assert_eq!(phase, "precommit");
    let old = StoreFingerprint::capture(&reader, Some(&update.request_id));
    assert_eq!(old, seeded);
    assert_eq!(old.cursor.as_deref(), Some("cursor-1"));
    assert_eq!(old.update_receipts, 0);
    release_barrier(&mut pre_stream);

    let (mut post_stream, phase) = server
        .accept_phase(child.child_mut(), TIMEOUT)
        .expect("postcommit barrier");
    assert_eq!(phase, "postcommit");
    let new = StoreFingerprint::capture(&reader, Some(&update.request_id));
    assert_eq!(new, control);
    assert_eq!(new.cursor.as_deref(), Some("cursor-2"));
    assert_eq!(new.update_receipts, 1);
    assert_eq!(new.update_batches, 1);
    release_barrier(&mut post_stream);
    let status = child.wait();
    assert!(status.success(), "reader control child failed: {status}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_a04_lease_refuses_competing_writer_and_restart_succeeds() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    use std::io::ErrorKind;
    use std::os::unix::process::ExitStatusExt;

    let seed = seed_batch();
    let update = update_batch();
    if std::env::var_os(CHILD_ENV).is_some() {
        let database = PathBuf::from(std::env::var_os(CHILD_DB).expect("child database"));
        let address = std::env::var(CHILD_BARRIER).expect("child barrier");
        let store = open_collector_when_available(&database);
        barrier_exchange(&address, "lease").unwrap();
        drop(store);
        return;
    }

    let dir = TempDir::new("lease");
    let db = dir.db();
    let seeded = seed_store(&db, &update.request_id);
    let control = control_fingerprint(&[seed, update.clone()]);
    assert_ne!(control, seeded);

    let server = BarrierServer::new();
    let mut child = ChildGuard::spawn(
        "v2_a04_lease_refuses_competing_writer_and_restart_succeeds",
        &[
            (CHILD_ENV, "lease".into()),
            (CHILD_DB, db.to_string_lossy().into_owned()),
            (CHILD_BARRIER, server.address()),
        ],
    );
    let (stream, phase) = server
        .accept_phase(child.child_mut(), TIMEOUT)
        .expect("lease holder barrier");
    assert_eq!(phase, "lease");
    assert!(matches!(
        Store::open_collector(&db),
        Err(StoreError::WriterLease(error)) if error.kind() == ErrorKind::WouldBlock
    ));
    assert!(matches!(
        Store::open(&db),
        Err(StoreError::WriterLease(error)) if error.kind() == ErrorKind::WouldBlock
    ));
    let reader = Store::open_read_only(&db).unwrap();
    assert_eq!(
        StoreFingerprint::capture(&reader, Some(&update.request_id)),
        seeded
    );
    drop(reader);

    let status = child.kill_and_wait();
    drop(stream);
    assert_eq!(status.signal(), Some(9));

    let mut reopened = open_collector_when_available(&db);
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Committed {
            inserted: update.observations.len()
        }
    );
    assert_eq!(
        StoreFingerprint::capture(&reopened, Some(&update.request_id)),
        control
    );
    assert_eq!(
        reopened.commit_batch(&update).unwrap(),
        CommitOutcome::Replay
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Eq, PartialEq)]
struct MaintenanceFingerprint {
    observations: Vec<(String, StoredObservation)>,
    cursor: Option<String>,
    total_receipts: usize,
    total_batches: usize,
    ready: bool,
    legacy_watermark: i64,
    position: Option<String>,
    end_position: Option<String>,
    summaries: Vec<(String, String, i64, i64, i64)>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl MaintenanceFingerprint {
    fn capture(store: &Store) -> Self {
        let (ready, legacy_watermark, position, end_position): (
            bool,
            i64,
            Option<String>,
            Option<String>,
        ) = store
            .connection
            .query_row(
                "SELECT ready, legacy_watermark, position, end_position
                 FROM agenturm_session_catalog_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        Self {
            observations: store.observations().unwrap(),
            cursor: store.source_cursor(SOURCE).unwrap(),
            total_receipts: total_count(&store.connection, "agenturm_ingest_receipts"),
            total_batches: total_count(&store.connection, "agenturm_history_batches"),
            ready,
            legacy_watermark,
            position,
            end_position,
            summaries: session_summaries(&store.connection),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn mark_catalog_not_ready(store: &Store) {
    let head: i64 = store
        .connection
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let end: Option<(String, i64, String, i64, i64)> = store
        .connection
        .query_row(
            "SELECT session_id, observed_at_unix_ns, event_id, revision, rowid
             FROM agenturm_observations INDEXED BY agenturm_observations_by_session
             WHERE session_id IS NOT NULL
             ORDER BY session_id DESC, observed_at_unix_ns DESC, event_id DESC,
                      revision DESC, rowid DESC
             LIMIT 1",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .unwrap();
    let end_json = end
        .map(|position| serde_json::to_string(&position).unwrap())
        .unwrap();
    store
        .connection
        .execute("DELETE FROM agenturm_session_summaries", [])
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE agenturm_session_catalog_state
             SET ready=0, legacy_watermark=?1, position=NULL, end_position=?2
             WHERE singleton=1",
            params![head, end_json],
        )
        .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn v2_a04_maintenance_cancellation_preserves_committed_state() {
    let _serial = TEST_SERIAL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let seed = maintenance_batch();
    let dir = TempDir::new("maintenance");
    let db = dir.db();
    let mut store = open_collector_when_available(&db);
    assert_eq!(
        store.commit_batch(&seed).unwrap(),
        CommitOutcome::Committed {
            inserted: seed.observations.len()
        }
    );
    mark_catalog_not_ready(&store);
    let before = MaintenanceFingerprint::capture(&store);
    assert!(!before.ready);
    assert!(before.summaries.is_empty());

    let mut ticks = 0_u32;
    store.connection.progress_handler(
        1,
        Some(move || {
            ticks += 1;
            ticks == 50
        }),
    );
    let cancelled = store.backfill_session_catalog(seed.observations.len());
    store.connection.progress_handler(0, None::<fn() -> bool>);
    assert!(
        matches!(
            cancelled,
            Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(error, _)))
                if error.code == rusqlite::ErrorCode::OperationInterrupted
        ),
        "expected maintenance cancellation, got {cancelled:?}"
    );
    assert_eq!(
        MaintenanceFingerprint::capture(&store),
        before,
        "cancelled maintenance must not publish partial state"
    );

    let progress = store.backfill_session_catalog(4096).unwrap();
    assert!(progress.ready);
    let resumed = MaintenanceFingerprint::capture(&store);
    assert_ne!(resumed, before);
    assert_eq!(resumed.observations, before.observations);
    assert_eq!(resumed.cursor, before.cursor);
    assert_eq!(resumed.total_receipts, before.total_receipts);
    assert_eq!(resumed.total_batches, before.total_batches);
    drop(store);

    let control_dir = TempDir::new("maintenance-control");
    let control_db = control_dir.db();
    let mut control = open_collector_when_available(&control_db);
    assert_eq!(
        control.commit_batch(&seed).unwrap(),
        CommitOutcome::Committed {
            inserted: seed.observations.len()
        }
    );
    mark_catalog_not_ready(&control);
    assert!(control.backfill_session_catalog(4096).unwrap().ready);
    assert_eq!(MaintenanceFingerprint::capture(&control), resumed);
}
