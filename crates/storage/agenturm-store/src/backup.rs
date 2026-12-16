//! Online SQLite backup of the Rust-owned store.

mod bundle;

use crate::{Store, StoreError};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags};
use std::error::Error;
use std::fmt;
#[cfg(unix)]
use std::fs::File;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const BACKUP_BUSY_WAIT: Duration = Duration::from_secs(5);
const BACKUP_RETRY_DELAY: Duration = Duration::from_millis(10);
const PAGES_PER_STEP: i32 = 128;

#[derive(Debug)]
pub enum BackupError {
    InvalidDestination,
    DestinationExists,
    Busy,
    InvalidSnapshot,
    InvalidBundle,
    Sidecar(String),
    PublishedDirectorySync(io::Error),
    Io(io::Error),
    Sqlite(rusqlite::Error),
    Store(StoreError),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDestination => f.write_str("backup destination needs a filename"),
            Self::DestinationExists => f.write_str("backup destination or a SQLite sidecar exists"),
            Self::Busy => f.write_str("SQLite backup remained busy"),
            Self::InvalidSnapshot => f.write_str("backup snapshot failed its integrity check"),
            Self::InvalidBundle => {
                f.write_str("directory is not a valid Agenturm workspace backup")
            }
            Self::Sidecar(error) => write!(f, "workspace backup sidecar: {error}"),
            Self::PublishedDirectorySync(error) => {
                write!(
                    f,
                    "backup was published but its directory could not be synced: {error}"
                )
            }
            Self::Io(error) => error.fmt(f),
            Self::Sqlite(error) => error.fmt(f),
            Self::Store(error) => error.fmt(f),
        }
    }
}

impl Error for BackupError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) | Self::PublishedDirectorySync(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Store(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<StoreError> for BackupError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl Store {
    /// Verifies SQLite consistency and foreign-key links without exposing
    /// individual database rows in its result.
    pub fn check_history_integrity(&self) -> crate::Result<()> {
        if self.history_integrity_passes()? {
            Ok(())
        } else {
            Err(StoreError::Invalid("history integrity check failed"))
        }
    }

    fn history_integrity_passes(&self) -> rusqlite::Result<bool> {
        let integrity: String = self
            .connection
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        let foreign_key_violation = self
            .connection
            .prepare("PRAGMA foreign_key_check")?
            .query([])?
            .next()?
            .is_some();
        Ok(integrity == "ok" && !foreign_key_violation)
    }

    /// Takes a consistent snapshot of committed data, including WAL frames.
    /// The verified result is a standalone SQLite file. A fresh path in an
    /// existing, user-controlled directory is required. The file can be opened
    /// directly as a Rust store, including for subsequent collection.
    /// Private content approvals require fresh authorization after restore.
    pub fn backup_to(&self, destination: impl AsRef<Path>) -> Result<(), BackupError> {
        let destination = destination.as_ref();
        let filename = destination
            .file_name()
            .ok_or(BackupError::InvalidDestination)?;
        let parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let destination = parent.join(filename);
        ensure_destination_is_fresh(&destination)?;

        let staging = StagingDirectory::new(&parent)?;
        let snapshot_path = staging.0.join("snapshot.sqlite");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let snapshot_file = options.open(&snapshot_path)?;
        let mut snapshot =
            Connection::open_with_flags(&snapshot_path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        copy_committed_snapshot(&self.connection, &mut snapshot)?;
        let staged = snapshot.transaction()?;
        crate::content_grant::disable_backup_grants(&staged)?;
        crate::retention::renew_read_incarnation(&staged)?;
        staged.commit()?;
        let journal_mode: String =
            snapshot.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(BackupError::InvalidSnapshot);
        }
        snapshot.close().map_err(|(_, error)| error)?;

        let restored = Self::open_read_only(&snapshot_path)?;
        if !restored.history_integrity_passes()? {
            return Err(BackupError::InvalidSnapshot);
        }
        drop(restored);
        snapshot_file.sync_all()?;
        drop(snapshot_file);

        ensure_destination_is_fresh(&destination)?;
        match publish_snapshot(&snapshot_path, &destination) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return Err(BackupError::DestinationExists);
            }
            Err(error) => return Err(error.into()),
        }
        drop(staging);
        #[cfg(unix)]
        sync_directory(&parent).map_err(BackupError::PublishedDirectorySync)?;
        Ok(())
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_snapshot(snapshot: &Path, destination: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    // Publish atomically with one link so a crash cannot leave the collector
    // with a multiply linked restore file that fails the writer lease. rustix
    // maps NOREPLACE to renameat2 on Linux and renameatx_np(RENAME_EXCL) on
    // macOS, so an existing target can never be overwritten.
    renameat_with(CWD, snapshot, CWD, destination, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn publish_snapshot(snapshot: &Path, destination: &Path) -> io::Result<()> {
    fs::hard_link(snapshot, destination)
}

#[cfg(unix)]
fn sync_directory_handle(directory: &File) -> io::Result<()> {
    match directory.sync_all() {
        Ok(()) => Ok(()),
        // APFS and other Darwin filesystems may reject directory fsync even
        // though the staged file and atomic rename are already durable.
        #[cfg(target_os = "macos")]
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::InvalidInput | ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    let directory = File::open(path)?;
    sync_directory_handle(&directory)
}

fn ensure_destination_is_fresh(destination: &Path) -> Result<(), BackupError> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut sibling = destination.as_os_str().to_owned();
        sibling.push(suffix);
        match fs::symlink_metadata(sibling) {
            Ok(_) => return Err(BackupError::DestinationExists),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static INTERRUPT_COPY_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn maybe_interrupt_copy() -> Result<(), BackupError> {
    INTERRUPT_COPY_AFTER.with(|remaining| match remaining.get() {
        Some(0) => {
            remaining.set(None);
            Err(BackupError::InvalidSnapshot)
        }
        Some(count) => {
            remaining.set(Some(count - 1));
            Ok(())
        }
        None => Ok(()),
    })
}

fn copy_committed_snapshot(from: &Connection, to: &mut Connection) -> Result<(), BackupError> {
    // An explicit read transaction pins a point-in-time source snapshot even
    // if other connections commit while SQLite copies the pages.
    let transaction = from.unchecked_transaction()?;
    transaction.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()))?;
    {
        let backup = Backup::new(&transaction, to)?;
        let mut last_progress = Instant::now();
        loop {
            match backup.step(PAGES_PER_STEP)? {
                StepResult::Done => break,
                StepResult::More => {
                    #[cfg(test)]
                    maybe_interrupt_copy()?;
                    last_progress = Instant::now();
                }
                StepResult::Busy | StepResult::Locked
                    if last_progress.elapsed() < BACKUP_BUSY_WAIT =>
                {
                    std::thread::sleep(BACKUP_RETRY_DELAY);
                }
                StepResult::Busy | StepResult::Locked => return Err(BackupError::Busy),
                _ => return Err(BackupError::InvalidSnapshot),
            }
        }
    }
    transaction.commit()?;
    Ok(())
}

struct StagingDirectory(PathBuf);

impl StagingDirectory {
    fn new(parent: &Path) -> io::Result<Self> {
        let builder = &mut DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        for _ in 0..32 {
            let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(
                ".agenturm-backup-{}-{sequence}",
                std::process::id()
            ));
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "could not reserve backup workspace",
        ))
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CommitOutcome, ObservationBatch, ObservationIdentity, ObservationKind, StoreError,
        StoredObservation, StoredScope,
    };
    use agenturm_kernel::ObservationQuery;

    fn batch(event_id: &str, expected: Option<&str>, next: &str) -> ObservationBatch {
        ObservationBatch::new_deterministic(
            "harness.test",
            expected.map(str::to_owned),
            next,
            vec![StoredObservation {
                event_id: event_id.into(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session".into()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap()
    }

    fn scratch() -> (StagingDirectory, PathBuf, PathBuf) {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let directory = StagingDirectory::new(&root).unwrap();
        let source = directory.0.join("source.sqlite");
        let dest = directory.0.join("restore.sqlite");
        (directory, source, dest)
    }

    fn assert_no_staging_directories(parent: &Path) {
        let leftovers: Vec<_> = fs::read_dir(parent)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(".agenturm-backup-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging directories remain: {leftovers:?}"
        );
    }

    #[test]
    fn online_backup_restores_committed_wal_observations_cursors_and_receipts() {
        let (directory, source, dest) = scratch();
        let mut collector = Store::open(&source).unwrap();
        let first = batch("event-1", None, "cursor-1");
        collector.commit_batch(&first).unwrap();
        assert!(
            directory
                .0
                .join("source.sqlite-wal")
                .metadata()
                .unwrap()
                .len()
                > 0
        );
        let source_snapshot = collector.observation_page(10).unwrap().snapshot_id;

        // An uncommitted writer transaction and a concurrent read-only reader
        // remain independent of the online snapshot.
        let mut other = Connection::open(&source).unwrap();
        let pending = other.transaction().unwrap();
        pending
            .execute(
                "UPDATE agenturm_source_state SET cursor = 'uncommitted'",
                [],
            )
            .unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let reader_source = source.clone();
        let reader = std::thread::spawn(move || {
            let reader = Store::open_read_only(&reader_source).unwrap();
            assert_eq!(reader.observations().unwrap().len(), 1);
            started_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            assert_eq!(reader.observations().unwrap().len(), 1);
        });
        started_rx.recv().unwrap();

        Store::open_read_only(&source)
            .unwrap()
            .backup_to(&dest)
            .unwrap();
        done_tx.send(()).unwrap();
        reader.join().unwrap();
        pending.rollback().unwrap();

        collector.check_history_integrity().unwrap();
        assert_eq!(
            collector.source_cursor("harness.test").unwrap().as_deref(),
            Some("cursor-1")
        );
        assert_no_staging_directories(&directory.0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let metadata = fs::metadata(&dest).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            assert_eq!(metadata.nlink(), 1);
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = dest.as_os_str().to_owned();
            sidecar.push(suffix);
            assert!(fs::symlink_metadata(sidecar).is_err());
        }

        // Reopen the restored snapshot read-only before allowing writes.
        {
            let restored = Store::open_read_only(&dest).unwrap();
            restored.check_history_integrity().unwrap();
            assert_eq!(restored.observations().unwrap().len(), 1);
            assert_eq!(
                restored.source_cursor("harness.test").unwrap().as_deref(),
                Some("cursor-1")
            );
            let page = restored.observation_page(10).unwrap();
            assert_eq!(page.observations.len(), 1);
            assert_ne!(page.snapshot_id, source_snapshot);
            let stale = ObservationQuery {
                snapshot_id: Some(source_snapshot),
                ..ObservationQuery::latest(10)
            };
            assert!(matches!(
                restored.query_observations(&stale),
                Err(StoreError::SnapshotReplaced)
            ));
        }

        let second = batch("event-2", Some("cursor-1"), "cursor-2");
        collector.commit_batch(&second).unwrap();
        let mut restored = Store::open_collector(&dest).unwrap();
        restored.check_history_integrity().unwrap();
        assert_eq!(restored.observations().unwrap().len(), 1);
        assert_eq!(
            restored.source_cursor("harness.test").unwrap().as_deref(),
            Some("cursor-1")
        );
        assert_eq!(
            restored.commit_batch(&first).unwrap(),
            CommitOutcome::Replay
        );
        assert_eq!(
            restored.commit_batch(&second).unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );
        assert_eq!(
            restored.observations().unwrap(),
            collector.observations().unwrap()
        );
        restored.check_history_integrity().unwrap();
    }

    #[test]
    fn backup_refuses_existing_destination_and_stale_sqlite_sidecars() {
        let (directory, source, dest) = scratch();
        let stale_wal = directory.0.join("restore.sqlite-wal");
        let store = Store::open(&source).unwrap();
        fs::write(&dest, b"existing").unwrap();
        assert!(matches!(
            store.backup_to(&dest),
            Err(BackupError::DestinationExists)
        ));
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
        fs::remove_file(&dest).unwrap();
        fs::write(&stale_wal, b"stale wal").unwrap();
        assert!(matches!(
            store.backup_to(&dest),
            Err(BackupError::DestinationExists)
        ));
        assert!(!dest.exists());
        assert_eq!(fs::read(&stale_wal).unwrap(), b"stale wal");
        assert!(matches!(
            store.backup_to(&source),
            Err(BackupError::DestinationExists)
        ));
        assert_no_staging_directories(&directory.0);
    }

    #[cfg(unix)]
    #[test]
    fn backup_refuses_symlinked_and_aliased_destinations_without_modifying_source() {
        use std::os::unix::fs::symlink;

        let (directory, source, dest) = scratch();
        let mut store = Store::open(&source).unwrap();
        store
            .commit_batch(&batch("event-1", None, "cursor-1"))
            .unwrap();

        let source_link = directory.0.join("source-link.sqlite");
        symlink(&source, &source_link).unwrap();
        assert!(matches!(
            store.backup_to(&source_link),
            Err(BackupError::DestinationExists)
        ));
        assert!(fs::symlink_metadata(&source_link).unwrap().is_symlink());

        let dangling = directory.0.join("dangling.sqlite");
        symlink(directory.0.join("missing.sqlite"), &dangling).unwrap();
        assert!(matches!(
            store.backup_to(&dangling),
            Err(BackupError::DestinationExists)
        ));
        assert!(!dangling.exists());
        assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());

        let stale_sidecar = directory.0.join("restore.sqlite-wal");
        symlink(&source, &stale_sidecar).unwrap();
        assert!(matches!(
            store.backup_to(&dest),
            Err(BackupError::DestinationExists)
        ));
        assert!(!dest.exists());
        assert!(fs::symlink_metadata(&stale_sidecar).unwrap().is_symlink());

        let alias = directory.0.join(".").join("source.sqlite");
        assert!(matches!(
            store.backup_to(&alias),
            Err(BackupError::DestinationExists)
        ));
        assert_no_staging_directories(&directory.0);
        store.check_history_integrity().unwrap();
        assert_eq!(store.observations().unwrap().len(), 1);
        assert_eq!(
            store
                .commit_batch(&batch("event-2", Some("cursor-1"), "cursor-2"))
                .unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );
    }

    #[test]
    fn history_integrity_check_rejects_foreign_key_violations_without_publishing_backup() {
        let (directory, source, dest) = scratch();
        let mut store = Store::open(&source).unwrap();
        store
            .commit_batch(&batch("event-1", None, "cursor-1"))
            .unwrap();
        store.check_history_integrity().unwrap();

        store
            .connection
            .pragma_update(None, "foreign_keys", "OFF")
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO agenturm_history_batches(request_id)
                 VALUES ('missing-receipt')",
                [],
            )
            .unwrap();
        store
            .connection
            .pragma_update(None, "foreign_keys", "ON")
            .unwrap();

        assert!(matches!(
            store.check_history_integrity(),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.backup_to(&dest),
            Err(BackupError::InvalidSnapshot)
        ));
        assert!(!dest.exists());
        assert_no_staging_directories(&directory.0);

        store
            .connection
            .execute(
                "DELETE FROM agenturm_history_batches
                 WHERE request_id = 'missing-receipt'",
                [],
            )
            .unwrap();
        store.check_history_integrity().unwrap();
        assert_eq!(store.observations().unwrap().len(), 1);
        assert_eq!(
            store
                .commit_batch(&batch("event-2", Some("cursor-1"), "cursor-2"))
                .unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );
    }

    #[test]
    fn interrupted_snapshot_copy_leaves_no_destination_and_removes_staging() {
        let (directory, source, dest) = scratch();
        let mut store = Store::open(&source).unwrap();
        store
            .commit_batch(&batch("event-1", None, "cursor-1"))
            .unwrap();
        // Ensure the SQLite backup spans more than one 128-page step so the
        // injected failure occurs mid-copy rather than before it starts.
        store
            .connection
            .execute(
                "INSERT INTO agenturm_store_meta(key, value)
                 VALUES ('backup-test-padding', zeroblob(2000000))",
                [],
            )
            .unwrap();

        INTERRUPT_COPY_AFTER.with(|remaining| remaining.set(Some(0)));
        assert!(matches!(
            store.backup_to(&dest),
            Err(BackupError::InvalidSnapshot)
        ));
        INTERRUPT_COPY_AFTER.with(|remaining| remaining.set(None));
        assert!(!dest.exists());
        assert_no_staging_directories(&directory.0);

        store.check_history_integrity().unwrap();
        assert_eq!(store.observations().unwrap().len(), 1);
        assert_eq!(
            store
                .commit_batch(&batch("event-2", Some("cursor-1"), "cursor-2"))
                .unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );

        store.backup_to(&dest).unwrap();
        assert_no_staging_directories(&directory.0);
        let restored = Store::open_read_only(&dest).unwrap();
        restored.check_history_integrity().unwrap();
        assert_eq!(restored.observations().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn backup_into_read_only_directory_fails_cleanly_and_keeps_store_usable() {
        use std::os::unix::fs::PermissionsExt;

        let (directory, source, _) = scratch();
        let readonly = directory.0.join("readonly");
        fs::create_dir(&readonly).unwrap();
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).unwrap();
        let mut store = Store::open(&source).unwrap();
        store
            .commit_batch(&batch("event-1", None, "cursor-1"))
            .unwrap();
        let dest = readonly.join("restore.sqlite");

        let error = store.backup_to(&dest).unwrap_err();
        assert!(
            matches!(&error, BackupError::Io(io_error) if io_error.kind() == ErrorKind::PermissionDenied),
            "unexpected error: {error:?}"
        );
        assert!(!dest.exists());
        assert_no_staging_directories(&readonly);
        store.check_history_integrity().unwrap();
        assert_eq!(store.observations().unwrap().len(), 1);
        assert_eq!(
            store
                .commit_batch(&batch("event-2", Some("cursor-1"), "cursor-2"))
                .unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );

        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
