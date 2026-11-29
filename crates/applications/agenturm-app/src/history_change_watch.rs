//! Cheap SQLite commit detection when another process owns local history.

use rusqlite::{Connection, OpenFlags};
use std::{
    path::Path,
    sync::mpsc,
    thread::{self, JoinHandle},
    time::Duration,
};

const CHANGE_CHECK_INTERVAL: Duration = Duration::from_millis(250);

pub(super) struct HistoryChangeWatch {
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl HistoryChangeWatch {
    pub(super) fn start(path: &Path, on_change: impl Fn() + Send + 'static) -> Option<Self> {
        let connection =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        // A locked or temporarily unavailable DB must not delay cockpit shutdown.
        connection.busy_timeout(Duration::ZERO).ok()?;
        let initial = data_version(&connection).ok()?;
        let (stop, shutdown) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("agenturm-history-change-watch".into())
            .spawn(move || {
                let mut previous = initial;
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    shutdown.recv_timeout(CHANGE_CHECK_INTERVAL)
                {
                    // data_version is cheap and connection-relative. Keep the
                    // same connection and do not hold a read transaction.
                    if let Ok(current) = data_version(&connection)
                        && current != previous
                    {
                        previous = current;
                        on_change();
                    }
                }
            })
            .ok()?;
        Some(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for HistoryChangeWatch {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn data_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.pragma_query_value(None, "data_version", |row| row.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_connection_wakes_the_reader_only_after_commit() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let dir = std::env::temp_dir().join(format!(
            "agenturm-history-watch-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        let path = dir.join("history.sqlite");
        let mut writer = Connection::open(&path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE evidence(id INTEGER)")
            .unwrap();
        let (wakes, receiver) = mpsc::channel();
        let _watch = HistoryChangeWatch::start(&path, move || {
            let _ = wakes.send(());
        })
        .unwrap();
        let pending = writer.transaction().unwrap();
        pending
            .execute_batch("INSERT INTO evidence VALUES (1)")
            .unwrap();
        assert_eq!(
            receiver.recv_timeout(CHANGE_CHECK_INTERVAL * 2),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        pending.commit().unwrap();
        receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            receiver.recv_timeout(CHANGE_CHECK_INTERVAL * 2),
            Err(mpsc::RecvTimeoutError::Timeout),
            "the same committed state must not cause repeated wakes"
        );
    }
}
