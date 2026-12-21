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
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU64, Ordering};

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
    VmSteps,
    PagerPageAcquisitions,
    MetricsFailure,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProgressSnapshot {
    pub vm_steps: u64,
    pub pager: PagerPageAcquisitions,
    pub stopped: Option<ProgressStop>,
}

struct ProgressState {
    database: *mut rusqlite::ffi::sqlite3,
    max_vm_steps: u64,
    max_pager_page_acquisitions: u64,
    vm_steps: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    stopped: AtomicU8,
    error_code: AtomicI32,
}

/// Installs a per-opcode guard for a bounded SQLite read.
///
/// The progress callback samples the aggregate cache hit/miss counters after
/// every VM opcode and interrupts at the first VM-step or pager-acquisition
/// ceiling. This measures SQLite pager-cache page acquisitions, not physical
/// disk I/O. It replaces any existing SQLite progress handler on this
/// connection and clears the handler when dropped.
pub struct PagerProgressGuard<'connection> {
    _connection: &'connection Connection,
    state: Box<ProgressState>,
    _not_send: PhantomData<Rc<()>>,
}

impl<'connection> PagerProgressGuard<'connection> {
    pub fn install(
        connection: &'connection Connection,
        max_vm_steps: u64,
        max_pager_page_acquisitions: u64,
    ) -> Result<Self, MetricsError> {
        if max_vm_steps == 0 || max_pager_page_acquisitions == 0 {
            return Err(MetricsError {
                code: rusqlite::ffi::SQLITE_MISUSE,
            });
        }
        // SAFETY: the guard borrows the connection for the callback lifetime.
        let database = unsafe { connection.handle() };
        let state = Box::new(ProgressState {
            database,
            max_vm_steps,
            max_pager_page_acquisitions,
            vm_steps: AtomicU64::new(0),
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
            vm_steps: self.state.vm_steps.load(Ordering::Relaxed),
            pager: PagerPageAcquisitions {
                cache_hits: self.state.cache_hits.load(Ordering::Relaxed),
                cache_misses: self.state.cache_misses.load(Ordering::Relaxed),
            },
            stopped: match self.state.stopped.load(Ordering::Relaxed) {
                1 => Some(ProgressStop::VmSteps),
                2 => Some(ProgressStop::PagerPageAcquisitions),
                3 => Some(ProgressStop::MetricsFailure),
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
    }
}

unsafe extern "C" fn progress_callback(context: *mut std::ffi::c_void) -> i32 {
    if context.is_null() {
        return 1;
    }
    // SAFETY: install() supplies a non-null pointer to a pinned Box<ProgressState>
    // and Drop unregisters the callback before the Box is freed.
    let state = unsafe { &*context.cast::<ProgressState>() };
    let vm_steps = state.vm_steps.fetch_add(1, Ordering::Relaxed) + 1;
    let hits = match status_value(state.database, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_HIT) {
        Ok(value) => value,
        Err(code) => {
            state.error_code.store(code, Ordering::Relaxed);
            state.stopped.store(3, Ordering::Relaxed);
            return 1;
        }
    };
    let misses = match status_value(state.database, rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS) {
        Ok(value) => value,
        Err(code) => {
            state.error_code.store(code, Ordering::Relaxed);
            state.stopped.store(3, Ordering::Relaxed);
            return 1;
        }
    };
    state.cache_hits.store(hits, Ordering::Relaxed);
    state.cache_misses.store(misses, Ordering::Relaxed);
    if vm_steps >= state.max_vm_steps {
        state.stopped.store(1, Ordering::Relaxed);
        1
    } else if hits.saturating_add(misses) >= state.max_pager_page_acquisitions {
        state.stopped.store(2, Ordering::Relaxed);
        1
    } else {
        0
    }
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
