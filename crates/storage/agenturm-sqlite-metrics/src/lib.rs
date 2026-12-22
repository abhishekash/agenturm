#![deny(unsafe_op_in_unsafe_fn)]

//! Safe, connection-scoped SQLite pager-cache counters.
//!
//! The counters aggregate all pager caches attached to one SQLite connection,
//! including `main`, `temp`, and attached databases. A page acquisition is
//! defined here as one `SQLITE_DBSTATUS_CACHE_HIT` or
//! `SQLITE_DBSTATUS_CACHE_MISS` increment. A miss is not a physical-disk-I/O
//! measurement: the page may be served by an operating-system cache, and the
//! counters do not identify which attached database caused an acquisition.

use rusqlite::Connection;
use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PagerPageAcquisitions {
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl PagerPageAcquisitions {
    pub fn page_acquisitions(self) -> u64 {
        self.cache_hits.saturating_add(self.cache_misses)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetricsError {
    code: i32,
}

impl fmt::Display for MetricsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "sqlite3_db_status failed with SQLite result code {}",
            self.code
        )
    }
}

impl std::error::Error for MetricsError {}

/// A reset-and-read scope for measuring pager-cache deltas on one connection.
///
/// SQLite's cache hit/miss counters are connection-wide accumulators. Starting
/// a scope resets those counters on every pager attached to this connection;
/// callers must not use another statement on the same connection concurrently
/// while the scope is active.
pub struct PagerPageScope<'connection> {
    connection: &'connection Connection,
}

impl<'connection> PagerPageScope<'connection> {
    pub fn start(connection: &'connection Connection) -> Result<Self, MetricsError> {
        reset_counter(connection, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT)?;
        reset_counter(connection, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS)?;
        Ok(Self { connection })
    }

    /// Reads the current deltas since [`Self::start`].
    pub fn snapshot(&self) -> Result<PagerPageAcquisitions, MetricsError> {
        Ok(PagerPageAcquisitions {
            cache_hits: read_counter(self.connection, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT)?,
            cache_misses: read_counter(self.connection, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressStop {
    PagerPageAcquisitions,
    MetricsFailure,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProgressSnapshot {
    /// Callback invocations are an approximate interruption mechanism, not VM
    /// opcode counts. Use [`StatementVmSnapshot`] for completed-statement work.
    pub progress_callbacks: u64,
    pub pager: PagerPageAcquisitions,
    pub stopped: Option<ProgressStop>,
}

struct ProgressState {
    database: *mut rusqlite::ffi::sqlite3,
    max_pager_page_acquisitions: u64,
    progress_callbacks: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    stopped: AtomicU8,
    error_code: AtomicI32,
}

/// Installs an approximate pager-cache interruption guard for one read.
///
/// SQLite progress callbacks are approximate sampling points. A callback can
/// observe a pager acquisition after the sampled value has crossed the
/// requested ceiling, and the callback count is not a VM-step measurement.
/// This guard only asks SQLite to interrupt once the sampled page-acquisition
/// delta is greater than the requested value. Callers must also inspect the
/// post-statement [`PagerPageScope`] delta and treat an exceeded measured
/// ceiling as incomplete/failing. This is not a strict runtime acquisition
/// ceiling and does not measure physical disk I/O.
///
/// SQLite exposes no getter for an already-installed progress handler. This
/// guard therefore composes only with handlers installed through
/// [`ProgressHandlerGuard`]: it refuses to replace a managed handler. Raw
/// `Connection::progress_handler` registrations cannot be detected or
/// composed; callers must not install this guard over one.
pub struct PagerProgressGuard<'connection> {
    _connection: &'connection Connection,
    database: *mut rusqlite::ffi::sqlite3,
    state: Box<ProgressState>,
    _not_send: PhantomData<Rc<()>>,
}

impl<'connection> PagerProgressGuard<'connection> {
    pub fn install(
        connection: &'connection Connection,
        max_pager_page_acquisitions: u64,
    ) -> Result<Self, MetricsError> {
        if max_pager_page_acquisitions == 0 {
            return Err(MetricsError {
                code: rusqlite::ffi::SQLITE_MISUSE,
            });
        }
        // SAFETY: the guard borrows the connection for the callback lifetime.
        let database = unsafe { connection.handle() };
        reserve_managed_handler(database)?;
        let state = Box::new(ProgressState {
            database,
            max_pager_page_acquisitions,
            progress_callbacks: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            cache_misses: AtomicU64::new(0),
            stopped: AtomicU8::new(0),
            error_code: AtomicI32::new(rusqlite::ffi::SQLITE_OK),
        });
        let context = (&*state as *const ProgressState).cast_mut().cast();
        // SAFETY: the boxed callback state remains at a stable address until
        // this guard is dropped. The guard borrows the connection, and Drop
        // unregisters the callback before the box is released. SQLite invokes
        // callbacks synchronously on the connection's executing thread.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(database, 1, Some(progress_callback), context)
        };
        Ok(Self {
            _connection: connection,
            database,
            state,
            _not_send: PhantomData,
        })
    }

    pub fn snapshot(&self) -> Result<ProgressSnapshot, MetricsError> {
        let code = self.state.error_code.load(Ordering::Relaxed);
        if code != rusqlite::ffi::SQLITE_OK {
            return Err(MetricsError { code });
        }
        Ok(ProgressSnapshot {
            progress_callbacks: self.state.progress_callbacks.load(Ordering::Relaxed),
            pager: PagerPageAcquisitions {
                cache_hits: self.state.cache_hits.load(Ordering::Relaxed),
                cache_misses: self.state.cache_misses.load(Ordering::Relaxed),
            },
            stopped: match self.state.stopped.load(Ordering::Relaxed) {
                1 => Some(ProgressStop::PagerPageAcquisitions),
                2 => Some(ProgressStop::MetricsFailure),
                _ => None,
            },
        })
    }
}

impl Drop for PagerProgressGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: the connection is still borrowed and the callback context is
        // still alive. Unregistering before the boxed state is dropped prevents
        // SQLite from retaining a dangling callback pointer.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(
                self.state.database,
                0,
                None,
                std::ptr::null_mut(),
            )
        };
        release_managed_handler(self.database);
    }
}

unsafe extern "C" fn progress_callback(context: *mut std::ffi::c_void) -> i32 {
    if context.is_null() {
        return 1;
    }
    // SAFETY: install() supplies a non-null pointer to a pinned Box<ProgressState>
    // and Drop unregisters the callback before the Box is freed.
    let state = unsafe { &*context.cast::<ProgressState>() };
    state.progress_callbacks.fetch_add(1, Ordering::Relaxed);
    let hits = match status_value(state.database, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT) {
        Ok(value) => value,
        Err(code) => {
            state.error_code.store(code, Ordering::Relaxed);
            state.stopped.store(2, Ordering::Relaxed);
            return 1;
        }
    };
    let misses = match status_value(state.database, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS) {
        Ok(value) => value,
        Err(code) => {
            state.error_code.store(code, Ordering::Relaxed);
            state.stopped.store(2, Ordering::Relaxed);
            return 1;
        }
    };
    state.cache_hits.store(hits, Ordering::Relaxed);
    state.cache_misses.store(misses, Ordering::Relaxed);
    if hits.saturating_add(misses) > state.max_pager_page_acquisitions {
        state.stopped.store(1, Ordering::Relaxed);
        1
    } else {
        0
    }
}

/// Managed callback for store cancellation. Managed handlers are exclusive per
/// connection; a pager guard refuses installation while one is active instead
/// of silently replacing it.
pub struct ProgressHandlerGuard<'connection> {
    database: *mut rusqlite::ffi::sqlite3,
    _connection: &'connection Connection,
    _state: Box<ManagedProgressState>,
    _not_send: PhantomData<Rc<()>>,
}

struct ManagedProgressState {
    callback: Box<dyn FnMut() -> bool>,
}

impl<'connection> ProgressHandlerGuard<'connection> {
    pub fn install(
        connection: &'connection Connection,
        callback_interval: i32,
        callback: impl FnMut() -> bool + 'static,
    ) -> Result<Self, MetricsError> {
        if callback_interval <= 0 {
            return Err(MetricsError {
                code: rusqlite::ffi::SQLITE_MISUSE,
            });
        }
        // SAFETY: this guard borrows the connection until it unregisters.
        let database = unsafe { connection.handle() };
        reserve_managed_handler(database)?;
        let state = Box::new(ManagedProgressState {
            callback: Box::new(callback),
        });
        let context = (&*state as *const ManagedProgressState).cast_mut().cast();
        // SAFETY: state is boxed for the callback lifetime and Drop clears the
        // callback before releasing it. SQLite invokes callbacks synchronously.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(
                database,
                callback_interval,
                Some(managed_progress_callback),
                context,
            )
        };
        Ok(Self {
            database,
            _connection: connection,
            _state: state,
            _not_send: PhantomData,
        })
    }
}

impl Drop for ProgressHandlerGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: the connection is still borrowed and the callback state is
        // alive until after this unregister call.
        unsafe {
            rusqlite::ffi::sqlite3_progress_handler(self.database, 0, None, std::ptr::null_mut())
        };
        release_managed_handler(self.database);
    }
}

unsafe extern "C" fn managed_progress_callback(context: *mut std::ffi::c_void) -> i32 {
    if context.is_null() {
        return 1;
    }
    // SAFETY: ProgressHandlerGuard owns this stable boxed state until Drop
    // unregisters the callback.
    let state = unsafe { &mut *context.cast::<ManagedProgressState>() };
    i32::from(catch_unwind(AssertUnwindSafe(|| (state.callback)())).unwrap_or(true))
}

/// Exact SQLite statement-status totals captured when each traced statement
/// completes. The SQLite trace hook is connection-wide and has no getter, so
/// this scope is exclusive and clears its own hook on drop; do not use it on a
/// connection with an independently installed trace callback.
pub struct StatementVmScope<'connection> {
    database: *mut rusqlite::ffi::sqlite3,
    _connection: &'connection Connection,
    state: Box<StatementVmState>,
    _not_send: PhantomData<Rc<()>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StatementVmSnapshot {
    pub vm_steps: u64,
    pub completed_statements: u64,
}

struct StatementVmState {
    vm_steps: AtomicU64,
    completed_statements: AtomicU64,
    error_code: AtomicI32,
}

impl<'connection> StatementVmScope<'connection> {
    pub fn start(connection: &'connection Connection) -> Result<Self, MetricsError> {
        // SAFETY: the scope borrows the connection for the trace lifetime.
        let database = unsafe { connection.handle() };
        let state = Box::new(StatementVmState {
            vm_steps: AtomicU64::new(0),
            completed_statements: AtomicU64::new(0),
            error_code: AtomicI32::new(rusqlite::ffi::SQLITE_OK),
        });
        let context = (&*state as *const StatementVmState).cast_mut().cast();
        // SAFETY: state stays at a stable address until Drop clears this hook.
        let result = unsafe {
            rusqlite::ffi::sqlite3_trace_v2(
                database,
                rusqlite::ffi::SQLITE_TRACE_STMT | rusqlite::ffi::SQLITE_TRACE_PROFILE,
                Some(statement_trace_callback),
                context,
            )
        };
        if result != rusqlite::ffi::SQLITE_OK {
            return Err(MetricsError { code: result });
        }
        Ok(Self {
            database,
            _connection: connection,
            state,
            _not_send: PhantomData,
        })
    }

    pub fn snapshot(&self) -> Result<StatementVmSnapshot, MetricsError> {
        let code = self.state.error_code.load(Ordering::Relaxed);
        if code != rusqlite::ffi::SQLITE_OK {
            return Err(MetricsError { code });
        }
        Ok(StatementVmSnapshot {
            vm_steps: self.state.vm_steps.load(Ordering::Relaxed),
            completed_statements: self.state.completed_statements.load(Ordering::Relaxed),
        })
    }
}

impl Drop for StatementVmScope<'_> {
    fn drop(&mut self) {
        // SAFETY: this scope owns the exclusive trace hook and still borrows
        // the connection. Clear the hook before its state is dropped.
        unsafe { rusqlite::ffi::sqlite3_trace_v2(self.database, 0, None, std::ptr::null_mut()) };
    }
}

/// A cheap completed-statement VM ceiling check bound to a [`StatementVmScope`].
///
/// Callers check this immediately after each SQL statement finishes and stop
/// before executing the next statement. The completed statement that crosses
/// the ceiling is allowed to finish and may itself exceed the ceiling; no
/// further statement runs in that read.
#[derive(Clone, Copy)]
pub struct StatementVmBudget<'scope, 'connection> {
    scope: &'scope StatementVmScope<'connection>,
    max_vm_steps: u64,
}

impl<'scope, 'connection> StatementVmBudget<'scope, 'connection> {
    pub fn new(scope: &'scope StatementVmScope<'connection>, max_vm_steps: u64) -> Self {
        Self {
            scope,
            max_vm_steps,
        }
    }

    /// Returns true once completed-statement VM steps exceed the ceiling.
    pub fn exceeded(&self) -> bool {
        self.scope.state.vm_steps.load(Ordering::Relaxed) > self.max_vm_steps
    }
}

unsafe extern "C" fn statement_trace_callback(
    event: u32,
    context: *mut std::ffi::c_void,
    statement: *mut std::ffi::c_void,
    _detail: *mut std::ffi::c_void,
) -> i32 {
    if context.is_null() || statement.is_null() {
        return rusqlite::ffi::SQLITE_OK;
    }
    // SAFETY: StatementVmScope owns this stable state and SQLite supplies the
    // live statement pointer only for the duration of this synchronous trace.
    let state = unsafe { &*context.cast::<StatementVmState>() };
    match event {
        rusqlite::ffi::SQLITE_TRACE_STMT => {
            // Reset the status so prepared statements reused more than once
            // are counted once per execution.
            unsafe {
                rusqlite::ffi::sqlite3_stmt_status(
                    statement.cast(),
                    rusqlite::ffi::SQLITE_STMTSTATUS_VM_STEP,
                    1,
                )
            };
        }
        rusqlite::ffi::SQLITE_TRACE_PROFILE => {
            let steps = unsafe {
                rusqlite::ffi::sqlite3_stmt_status(
                    statement.cast(),
                    rusqlite::ffi::SQLITE_STMTSTATUS_VM_STEP,
                    0,
                )
            };
            if steps < 0 {
                state
                    .error_code
                    .store(rusqlite::ffi::SQLITE_ERROR, Ordering::Relaxed);
            } else {
                state.vm_steps.fetch_add(steps as u64, Ordering::Relaxed);
                state.completed_statements.fetch_add(1, Ordering::Relaxed);
            }
        }
        _ => {}
    }
    rusqlite::ffi::SQLITE_OK
}

fn managed_handlers() -> &'static Mutex<HashSet<usize>> {
    static HANDLERS: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    HANDLERS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn reserve_managed_handler(database: *mut rusqlite::ffi::sqlite3) -> Result<(), MetricsError> {
    let key = database as usize;
    let mut handlers = managed_handlers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !handlers.insert(key) {
        return Err(MetricsError {
            code: rusqlite::ffi::SQLITE_MISUSE,
        });
    }
    Ok(())
}

fn release_managed_handler(database: *mut rusqlite::ffi::sqlite3) {
    managed_handlers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&(database as usize));
}

fn status_value(database: *mut rusqlite::ffi::sqlite3, operation: i32) -> Result<u64, i32> {
    let mut current = 0;
    let mut highwater = 0;
    // SAFETY: the database pointer is the live connection handle held by the
    // guard. Both output pointers refer to valid stack integers and SQLite
    // does not retain them. This function runs synchronously on that connection.
    let result = unsafe {
        rusqlite::ffi::sqlite3_db_status(database, operation, &mut current, &mut highwater, 0)
    };
    if result != rusqlite::ffi::SQLITE_OK {
        return Err(result);
    }
    u64::try_from(current).map_err(|_| rusqlite::ffi::SQLITE_ERROR)
}

fn reset_counter(connection: &Connection, operation: i32) -> Result<(), MetricsError> {
    let mut current = 0;
    let mut highwater = 0;
    // SAFETY: rusqlite keeps the connection alive and exclusively borrowed for
    // this call. sqlite3_db_status reads/resets only the selected pager counter
    // and does not retain the handle or pointers.
    let result = unsafe {
        rusqlite::ffi::sqlite3_db_status(
            connection.handle(),
            operation,
            &mut current,
            &mut highwater,
            1,
        )
    };
    if result == rusqlite::ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(MetricsError { code: result })
    }
}

fn read_counter(connection: &Connection, operation: i32) -> Result<u64, MetricsError> {
    let mut current = 0;
    let mut highwater = 0;
    // SAFETY: rusqlite keeps the connection alive and exclusively borrowed for
    // this call. sqlite3_db_status writes only to the two valid stack pointers
    // and does not retain them or the connection handle.
    let result = unsafe {
        rusqlite::ffi::sqlite3_db_status(
            connection.handle(),
            operation,
            &mut current,
            &mut highwater,
            0,
        )
    };
    if result == rusqlite::ffi::SQLITE_OK {
        u64::try_from(current).map_err(|_| MetricsError {
            code: rusqlite::ffi::SQLITE_ERROR,
        })
    } else {
        Err(MetricsError { code: result })
    }
}

#[cfg(test)]
mod v2_d13_harness;

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn reports_cold_then_warm_pager_cache_scopes() {
        let connection = Connection::open_in_memory().expect("open test database");
        connection
            .execute_batch(
                "CREATE TABLE sample(value TEXT);
                 INSERT INTO sample VALUES ('a'), ('b'), ('c');",
            )
            .expect("seed test database");
        connection
            .execute_batch("PRAGMA shrink_memory;")
            .expect("clear the cold pager cache");

        let cold_scope = PagerPageScope::start(&connection).expect("start cold pager measurement");
        let cold_value: String = connection
            .query_row("SELECT value FROM sample WHERE value='b'", [], |row| {
                row.get(0)
            })
            .expect("read cold sample");
        let cold = cold_scope.snapshot().expect("read cold pager counters");
        assert_eq!(cold_value, "b");
        assert!(cold.page_acquisitions() > 0);

        let warm_scope = PagerPageScope::start(&connection).expect("start warm pager measurement");
        let warm_value: String = connection
            .query_row("SELECT value FROM sample WHERE value='b'", [], |row| {
                row.get(0)
            })
            .expect("read warm sample");
        let warm = warm_scope.snapshot().expect("read warm pager counters");
        assert_eq!(warm_value, "b");
        assert!(warm.page_acquisitions() > 0);
        assert!(warm.cache_misses <= cold.cache_misses);
    }

    #[test]
    fn managed_progress_handler_is_not_replaced_by_pager_guard() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let connection = Connection::open_in_memory().expect("open test database");
        let cancel = Arc::new(AtomicBool::new(true));
        let cancel_callback = Arc::clone(&cancel);
        let handler = ProgressHandlerGuard::install(&connection, 1, move || {
            cancel_callback.load(Ordering::Acquire)
        })
        .expect("install managed cancellation handler");
        assert!(
            PagerProgressGuard::install(&connection, 100).is_err(),
            "pager guard must refuse to replace a managed store cancellation handler"
        );
        let result = connection.execute_batch(
            "WITH RECURSIVE counter(value) AS (
                 SELECT 1 UNION ALL SELECT value + 1 FROM counter WHERE value < 100000
             ) SELECT sum(value) FROM counter;",
        );
        assert!(
            matches!(
                result,
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.code == rusqlite::ErrorCode::OperationInterrupted
            ),
            "the existing cancellation handler remains active: {result:?}"
        );
        drop(handler);
    }

    #[test]
    fn statement_vm_scope_reports_exact_statement_status_work() {
        let connection = Connection::open_in_memory().expect("open test database");
        connection
            .execute_batch("CREATE TABLE sample(value); INSERT INTO sample VALUES (1),(2),(3);")
            .expect("seed test database");
        let scope = StatementVmScope::start(&connection).expect("start exact VM scope");
        let mut statement = connection
            .prepare("SELECT value FROM sample ORDER BY value")
            .expect("prepare measured statement");
        let values = statement
            .query_map([], |row| row.get::<_, i64>(0))
            .expect("query measured statement")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect measured statement");
        let exact_steps = statement.get_status(rusqlite::StatementStatus::VmStep);
        assert_eq!(values, vec![1, 2, 3]);
        drop(statement);
        let snapshot = scope.snapshot().expect("read exact VM scope");
        assert_eq!(snapshot.completed_statements, 1);
        assert_eq!(
            snapshot.vm_steps,
            u64::try_from(exact_steps).expect("nonnegative exact statement VM steps")
        );
    }

    #[test]
    fn counters_aggregate_attached_database_pagers() {
        let connection = Connection::open_in_memory().expect("open main database");
        connection
            .execute_batch(
                "ATTACH DATABASE ':memory:' AS attached;
                 CREATE TABLE attached.sample(value TEXT);
                 INSERT INTO attached.sample VALUES ('attached-page');",
            )
            .expect("seed attached database");
        let scope = PagerPageScope::start(&connection).expect("start attached measurement");
        let value: String = connection
            .query_row("SELECT value FROM attached.sample", [], |row| row.get(0))
            .expect("read attached database");
        let counters = scope.snapshot().expect("read aggregate counters");
        assert_eq!(value, "attached-page");
        assert!(counters.page_acquisitions() > 0);
    }
}
