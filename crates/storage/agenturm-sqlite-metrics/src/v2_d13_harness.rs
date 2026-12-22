//! D13 runtime pager-boundary harness.
//!
//! These tests pin the SQLite behavior behind the D13 hard-bound verdict:
//! `sqlite3_progress_handler` samples cache counters during VM execution, so a
//! single statement (or even schema preparation before a statement completes)
//! can acquire more pages than the requested ceiling before interruption.
//! The counters are exact after execution, but they are observed after the
//! page acquisition, not enforceable before it.

use crate::{PagerPageScope, PagerProgressGuard, ProgressStop, StatementVmScope};
use rusqlite::{Connection, ErrorCode};
use std::fs;
use std::path::{Path, PathBuf};

const PAD_BYTES: usize = 800;
const ROW_COUNT: i64 = 200;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&root).expect("create approved synthetic test root");
        let path = root.join(format!(
            "agenturm-v2-d13-metrics-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_extension("sqlite-wal"));
        let _ = fs::remove_file(self.0.with_extension("sqlite-shm"));
    }
}

fn seed_schema(connection: &Connection) {
    connection
        .execute_batch(&format!(
            "CREATE TABLE sample(id INTEGER PRIMARY KEY, pad TEXT NOT NULL);
             WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<{ROW_COUNT})
             INSERT INTO sample SELECT x, printf('%0{PAD_BYTES}d', x) FROM n;"
        ))
        .expect("seed synthetic pager fixture");
}

#[derive(Debug)]
struct PreparedBoundary {
    maximum: u64,
    total_pager: u64,
    overshoot: u64,
    callbacks: u64,
    stopped: Option<ProgressStop>,
    vm_steps: u64,
    completed_statements: u64,
    rows: usize,
    interrupted: bool,
}

fn measure_prepared_statement(
    connection: &Connection,
    sql: &str,
    maximum: u64,
) -> PreparedBoundary {
    connection
        .execute_batch("PRAGMA shrink_memory;")
        .expect("evict synthetic pager cache");
    // Prepare outside the budget scope so every counted acquisition belongs to
    // statement execution, not schema preparation.
    let mut statement = connection.prepare(sql).expect("prepare measured statement");
    let scope = PagerPageScope::start(connection).expect("start pager scope");
    let vm = StatementVmScope::start(connection).expect("start VM scope");
    let guard = PagerProgressGuard::install(connection, maximum).expect("install progress guard");
    let mut rows = 0usize;
    let mut interrupted = false;
    match statement.query_map([], |row| row.get::<_, i64>(0)) {
        Ok(mapped) => {
            for row in mapped {
                match row {
                    Ok(_) => rows += 1,
                    Err(_) => {
                        interrupted = true;
                        break;
                    }
                }
            }
        }
        Err(_) => interrupted = true,
    }
    drop(statement);
    let progress = guard.snapshot().expect("progress snapshot");
    let vm_snapshot = vm.snapshot().expect("VM snapshot");
    // Snapshot the pager scope after dropping the progress guard so the final
    // delta is not masked by callback state.
    drop(guard);
    drop(vm);
    let pager = scope
        .snapshot()
        .expect("pager snapshot")
        .page_acquisitions();
    PreparedBoundary {
        maximum,
        total_pager: pager,
        overshoot: pager.saturating_sub(maximum),
        callbacks: progress.progress_callbacks,
        stopped: progress.stopped,
        vm_steps: vm_snapshot.vm_steps,
        completed_statements: vm_snapshot.completed_statements,
        rows,
        interrupted,
    }
}

#[test]
fn v2_d13_sqlite_prepared_statement_sampling_overshoots_ceiling() {
    let connection = Connection::open_in_memory().expect("open synthetic database");
    seed_schema(&connection);

    for maximum in [1_u64, 2, 4, 8, 16, 32] {
        let measured =
            measure_prepared_statement(&connection, "SELECT sum(id) FROM sample", maximum);
        println!(
            "D13_SQLITE_PREPARED maximum={} pager={} overshoot={} callbacks={} stopped={:?} vm_steps={} statements={} rows={} interrupted={}",
            measured.maximum,
            measured.total_pager,
            measured.overshoot,
            measured.callbacks,
            measured.stopped,
            measured.vm_steps,
            measured.completed_statements,
            measured.rows,
            measured.interrupted,
        );
        assert!(
            measured.total_pager > maximum,
            "progress sampling must expose overshoot at ceiling {maximum}, observed {}",
            measured.total_pager
        );
        assert!(measured.overshoot >= 1);
        assert!(measured.callbacks > 0);
        assert_eq!(
            measured.stopped,
            Some(ProgressStop::PagerPageAcquisitions),
            "guard must stop only after observing the exceeded sampled counter"
        );
        assert!(measured.interrupted);
        assert!(measured.completed_statements > 0);
        assert!(measured.vm_steps > 0);
    }
}

#[test]
fn v2_d13_sqlite_fresh_prepare_work_precedes_statement_accounting() {
    let scratch = Scratch::new();
    {
        let connection = Connection::open(scratch.path()).expect("open synthetic file database");
        connection
            .execute_batch("PRAGMA journal_mode=WAL;")
            .expect("enable WAL");
        seed_schema(&connection);
        connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint synthetic database");
    }

    // A fresh connection has an empty schema cache. Preparing the first
    // statement scans SQLite schema pages before any VM step or completed
    // statement exists to account for them.
    let connection = Connection::open(scratch.path()).expect("reopen synthetic file database");
    connection
        .execute_batch("PRAGMA shrink_memory;")
        .expect("evict fresh pager cache");
    let scope = PagerPageScope::start(&connection).expect("start pager scope");
    let vm = StatementVmScope::start(&connection).expect("start VM scope");
    let guard = PagerProgressGuard::install(&connection, 1).expect("install guard");
    let prepared = connection.prepare("SELECT id FROM sample WHERE id=1");
    let error = prepared.err();
    let prepared_is_interrupted = matches!(
        &error,
        Some(rusqlite::Error::SqliteFailure(code, _))
            if code.code == ErrorCode::OperationInterrupted
    );
    let progress = guard.snapshot().expect("progress snapshot");
    let vm_snapshot = vm.snapshot().expect("VM snapshot");
    drop(guard);
    drop(vm);
    let pager = scope
        .snapshot()
        .expect("pager snapshot")
        .page_acquisitions();
    let overshoot = pager.saturating_sub(1);
    println!(
        "D13_SQLITE_FRESH_PREPARE maximum=1 pager={} overshoot={} callbacks={} stopped={:?} vm_steps={} statements={} interrupted={}",
        pager,
        overshoot,
        progress.progress_callbacks,
        progress.stopped,
        vm_snapshot.vm_steps,
        vm_snapshot.completed_statements,
        prepared_is_interrupted,
    );
    assert!(
        prepared_is_interrupted,
        "pager guard must interrupt schema preparation at the one-unit boundary"
    );
    assert_eq!(
        pager, 2,
        "fresh schema preparation must observe exactly one page beyond the one-unit boundary"
    );
    assert_eq!(overshoot, 1);
    assert!(progress.progress_callbacks > 0);
    assert_eq!(progress.stopped, Some(ProgressStop::PagerPageAcquisitions));
    assert_eq!(
        vm_snapshot.completed_statements, 0,
        "prepare work is not represented by completed-statement VM accounting"
    );
    assert_eq!(vm_snapshot.vm_steps, 0);
}
