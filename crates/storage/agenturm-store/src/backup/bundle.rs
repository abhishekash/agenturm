//! Portable history and saved workbench backups.

#[path = "compact.rs"]
mod compact;

use super::{
    BackupError, StagingDirectory, Store, copy_committed_snapshot, ensure_destination_is_fresh,
};
use crate::{ReviewLedger, WorkspaceLedger, review_ledger, workspace_ledger};
use rusqlite::{Connection, OpenFlags, params};
#[cfg(unix)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const HISTORY: &str = "history.sqlite";
const MANIFEST: &str = "agenturm-workspace-backup";
const MAGIC: &str = "agenturm-workspace-backup/1";
const ARCHIVE_BINDING: [u8; 32] = [0; 32];
type Result<T> = std::result::Result<T, BackupError>;

#[derive(Clone, Copy)]
enum Sidecar {
    Workspace,
    Review,
}

impl Sidecar {
    fn filename(self) -> &'static str {
        match self {
            Self::Workspace => "history.sqlite.workspace.sqlite",
            Self::Review => "history.sqlite.reviews.sqlite",
        }
    }

    fn ready(self, db: &Connection) -> Result<bool> {
        match self {
            Self::Workspace => workspace_ledger::schema_version(db)
                .map(|version| version != 0)
                .map_err(sidecar_error),
            Self::Review => review_ledger::ledger_initialized(db).map_err(sidecar_error),
        }
    }

    fn tables(self) -> &'static [&'static str] {
        match self {
            Self::Workspace => &[
                "agenturm_saved_tasks",
                "agenturm_saved_handoffs",
                "agenturm_seen_requests",
            ],
            Self::Review => &["agenturm_review_marks", "agenturm_review_notes"],
        }
    }
}

impl Store {
    /// Publishes a portable backup directory containing the history database
    /// and any saved workbench/review state for that history. Restore the
    /// archive with `restore_workspace_bundle` before opening its sidecars.
    pub fn backup_workspace_bundle(
        history_path: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<()> {
        let history_path = history_path.as_ref().canonicalize()?;
        let history = Self::open_read_only(&history_path)?;
        let workspace = WorkspaceLedger::open(&history_path).map_err(sidecar_error)?;
        let review = ReviewLedger::open(&history_path).map_err(sidecar_error)?;
        with_private_destination(destination.as_ref(), |staging| {
            // Sidecars are captured before the history checkpoint so their
            // acknowledged history cannot come from a future main snapshot.
            let has_workspace = copy_optional(
                workspace.open_for_backup().map_err(sidecar_error)?,
                staging,
                Sidecar::Workspace,
                workspace.backup_binding(),
                ARCHIVE_BINDING,
                false,
            )?;
            let has_review = copy_optional(
                review.open_for_backup().map_err(sidecar_error)?,
                staging,
                Sidecar::Review,
                review.backup_binding(),
                ARCHIVE_BINDING,
                false,
            )?;
            history.backup_to(staging.join(HISTORY))?;
            if WorkspaceLedger::open(&history_path)
                .map_err(sidecar_error)?
                .backup_binding()
                != workspace.backup_binding()
                || ReviewLedger::open(&history_path)
                    .map_err(sidecar_error)?
                    .backup_binding()
                    != review.backup_binding()
            {
                return Err(BackupError::InvalidSnapshot);
            }
            let mut manifest = private_file(&staging.join(MANIFEST))?;
            writeln!(
                manifest,
                "{MAGIC}\n{}\n{}",
                u8::from(has_workspace),
                u8::from(has_review)
            )?;
            manifest.sync_all()?;
            Ok(())
        })
    }

    /// Restores a portable backup to a new private directory. Open the
    /// resulting `history.sqlite` normally. Restore rebinds companion rows
    /// to the new history file and keeps private-content approvals disabled.
    pub fn restore_workspace_bundle(
        archive: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<()> {
        let archive = archive.as_ref().canonicalize()?;
        let manifest = read_manifest(&archive)?;
        let history_path = archive.join(HISTORY);
        validate_archive_database(&history_path)?;
        let history = Self::open_read_only(&history_path)?;
        with_private_destination(destination.as_ref(), |staging| {
            let restored_history = staging.join(HISTORY);
            history.backup_to(&restored_history)?;
            for (present, kind) in manifest
                .into_iter()
                .zip([Sidecar::Workspace, Sidecar::Review])
            {
                let path = archive.join(kind.filename());
                if !present {
                    match path.symlink_metadata() {
                        Err(error) if error.kind() == ErrorKind::NotFound => continue,
                        Ok(_) => return Err(BackupError::InvalidBundle),
                        Err(error) => return Err(error.into()),
                    }
                }
                validate_archive_database(&path)?;
                let binding = match kind {
                    Sidecar::Workspace => WorkspaceLedger::open(&restored_history)
                        .map_err(sidecar_error)?
                        .backup_binding(),
                    Sidecar::Review => ReviewLedger::open(&restored_history)
                        .map_err(sidecar_error)?
                        .backup_binding(),
                };
                let database = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
                )?;
                if !copy_optional(
                    Some(database),
                    staging,
                    kind,
                    ARCHIVE_BINDING,
                    binding,
                    false,
                )? {
                    return Err(BackupError::InvalidBundle);
                }
            }
            Ok(())
        })
    }
}

impl crate::CompactStore {
    /// Publishes a portable workspace bundle from an exact compact-v4 history.
    ///
    /// This is deliberately separate from the legacy `Store` backup path:
    /// compact and legacy database formats are never converted implicitly.
    pub fn backup_workspace_bundle_v4(
        history_path: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<()> {
        compact::backup_workspace_bundle_v4(history_path.as_ref(), destination.as_ref())
    }

    /// Restores a compact-v4 workspace bundle to a new private directory.
    /// Content approvals are disabled and its read incarnation is renewed.
    pub fn restore_workspace_bundle_v4(
        archive: impl AsRef<Path>,
        destination: impl AsRef<Path>,
    ) -> Result<()> {
        compact::restore_workspace_bundle_v4(archive.as_ref(), destination.as_ref())
    }
}

impl WorkspaceLedger {
    /// Publish an online SQLite archive of saved tasks, handoffs and their
    /// attached workbench data for the current history binding.
    pub fn backup_tasks_to(&self, destination: impl AsRef<Path>) -> Result<()> {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = destination;
            Err(io::Error::new(
                ErrorKind::Unsupported,
                "task backup requires Linux or macOS",
            )
            .into())
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{Mode, OFlags, RenameFlags, open, renameat_with};
            use std::os::unix::fs::MetadataExt;

            let destination = std::path::absolute(destination.as_ref())?;
            let name = destination
                .file_name()
                .ok_or(BackupError::InvalidDestination)?;
            let parent = destination
                .parent()
                .ok_or(BackupError::InvalidDestination)?;
            if parent.canonicalize()? != parent {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "task archive parent must be an existing directory without symlinks",
                )
                .into());
            }
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let parent_fd =
                File::from(open(parent, flags, Mode::empty()).map_err(io::Error::from)?);
            let parent_identity = parent_fd.metadata()?;
            ensure_destination_is_fresh(&destination)?;
            let identity = self
                .task_archive_identity()
                .map_err(sidecar_error)?
                .ok_or_else(|| sidecar_error("no saved task ledger exists"))?;
            let source = self.open_for_backup().map_err(sidecar_error)?;
            if self.task_archive_identity().map_err(sidecar_error)? != Some(identity) {
                return Err(BackupError::InvalidSnapshot);
            }
            let staging = StagingDirectory::new(parent)?;
            let staging_fd = open(&staging.0, flags, Mode::empty()).map_err(io::Error::from)?;
            let binding = self.backup_binding();
            if !copy_optional(
                source,
                &staging.0,
                Sidecar::Workspace,
                binding,
                binding,
                true,
            )? {
                return Err(sidecar_error("no saved task ledger exists"));
            }
            if self.task_archive_identity().map_err(sidecar_error)? != Some(identity) {
                return Err(BackupError::InvalidSnapshot);
            }
            let current_parent = parent.symlink_metadata()?;
            if !current_parent.is_dir()
                || (current_parent.dev(), current_parent.ino())
                    != (parent_identity.dev(), parent_identity.ino())
            {
                return Err(BackupError::InvalidDestination);
            }
            ensure_destination_is_fresh(&destination)?;
            renameat_with(
                &staging_fd,
                Sidecar::Workspace.filename(),
                &parent_fd,
                name,
                RenameFlags::NOREPLACE,
            )
            .map_err(|error| {
                if error == rustix::io::Errno::EXIST {
                    BackupError::DestinationExists
                } else {
                    io::Error::from(error).into()
                }
            })?;
            super::sync_directory_handle(&parent_fd)
                .map_err(BackupError::PublishedDirectorySync)?;
            Ok(())
        }
    }
}

fn sidecar_error(error: impl std::fmt::Display) -> BackupError {
    BackupError::Sidecar(error.to_string())
}

fn copy_optional(
    database: Option<Connection>,
    staging: &Path,
    kind: Sidecar,
    source_binding: [u8; 32],
    destination_binding: [u8; 32],
    tasks_only: bool,
) -> Result<bool> {
    let Some(database) = database else {
        return Ok(false);
    };
    if !kind.ready(&database)? {
        return Ok(false);
    }
    let path = staging.join(kind.filename());
    let file = private_file(&path)?;
    let mut copy = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    copy_committed_snapshot(&database, &mut copy)?;
    if !kind.ready(&copy)? {
        return Err(BackupError::InvalidSnapshot);
    }
    let mode: String = copy.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(BackupError::InvalidSnapshot);
    }
    copy.execute_batch(
        "PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF",
    )?;
    let transaction = copy.transaction()?;
    for table in kind.tables() {
        if *table == "agenturm_review_notes"
            && transaction.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?
                == 1
        {
            continue;
        }
        let removed = transaction.execute(
            &format!("DELETE FROM {table} WHERE history_binding <> ?1"),
            [source_binding],
        )?;
        if source_binding == ARCHIVE_BINDING && removed != 0 {
            return Err(BackupError::InvalidBundle);
        }
        transaction.execute(
            &format!("UPDATE {table} SET history_binding = ?2 WHERE history_binding = ?1"),
            params![source_binding, destination_binding],
        )?;
    }
    if tasks_only {
        transaction.execute("DELETE FROM agenturm_seen_requests", [])?;
    }
    transaction.commit()?;
    // Remove freed pages which may contain a replaced history's private notes.
    copy.execute_batch("VACUUM")?;
    let integrity: String = copy.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    let has_bad_reference = copy
        .prepare("PRAGMA foreign_key_check")?
        .query([])?
        .next()?
        .is_some();
    if integrity != "ok" || has_bad_reference {
        return Err(BackupError::InvalidSnapshot);
    }
    copy.close().map_err(|(_, error)| error)?;
    file.sync_all()?;
    Ok(true)
}

fn private_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

fn read_manifest(archive: &Path) -> Result<[bool; 2]> {
    let path = archive.join(MANIFEST);
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.len() > 128 {
        return Err(BackupError::InvalidBundle);
    }
    let mut contents = String::new();
    std::fs::File::open(path)?
        .take(128)
        .read_to_string(&mut contents)?;
    let mut lines = contents.lines();
    if lines.next() != Some(MAGIC) {
        return Err(BackupError::InvalidBundle);
    }
    let mut presence = [false; 2];
    for present in &mut presence {
        *present = match lines.next() {
            Some("0") => false,
            Some("1") => true,
            _ => return Err(BackupError::InvalidBundle),
        };
    }
    if lines.next().is_some() {
        return Err(BackupError::InvalidBundle);
    }
    Ok(presence)
}

fn validate_archive_database(path: &Path) -> Result<()> {
    if !path.symlink_metadata()?.is_file() {
        return Err(BackupError::InvalidBundle);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sibling = path.as_os_str().to_owned();
        sibling.push(suffix);
        match fs::symlink_metadata(PathBuf::from(sibling)) {
            Ok(_) => return Err(BackupError::InvalidBundle),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn with_private_destination(
    destination: &Path,
    write: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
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
    write(&staging.0)?;
    #[cfg(unix)]
    super::sync_directory(&staging.0)?;
    publish_directory(&staging.0, &destination)?;
    #[cfg(unix)]
    super::sync_directory(&parent).map_err(BackupError::PublishedDirectorySync)?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_directory(staging: &Path, destination: &Path) -> Result<()> {
    match super::publish_snapshot(staging, destination) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            Err(BackupError::DestinationExists)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn publish_directory(_staging: &Path, _destination: &Path) -> Result<()> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "workspace backup and restore require Linux or macOS",
    )
    .into())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::{
        ContentGrantScope, ContentKind, ObservationBatch, ObservationIdentity, ObservationKind,
        ReviewKey, ReviewVersion, StoredObservation, StoredScope, WorkspaceAnchor,
        WorkspaceGitDiff, WorkspaceGitSnapshot,
    };
    use agenturm_kernel::ExtensionId;

    fn scratch() -> StagingDirectory {
        let root = std::env::temp_dir().canonicalize().unwrap();
        StagingDirectory::new(&root).unwrap()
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

    fn copy_archive(source: &Path, destination: &Path) {
        fs::create_dir(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }

    #[test]
    fn task_archive_copies_committed_tasks_and_handoffs_for_its_history_only() {
        let scratch = scratch();
        let history = scratch.0.join("history.sqlite");
        let stale = {
            let _writer = Store::open_collector(&history).unwrap();
            let stale = WorkspaceLedger::open(&history).unwrap();
            stale
                .create_task(None, "Old task", "OBSOLETE_PRIVATE_TASK_NOTE")
                .unwrap();
            stale
        };
        fs::rename(&history, scratch.0.join("old.sqlite")).unwrap();
        let mut writer = Store::open_collector(&history).unwrap();
        let first = seed(&mut writer, "harness.pi", "first");
        let second = seed(&mut writer, "harness.kiro", "second");
        let ledger = WorkspaceLedger::open(&history).unwrap();
        let task = ledger
            .create_task(Some(&first), "Committed title", "Keep this task note")
            .unwrap();
        ledger
            .create_handoff(&first, &second, "Keep this handoff")
            .unwrap();
        assert!(ledger.mark_request_seen(&second, "request", 0).unwrap());

        let archive = scratch.0.join("tasks.sqlite");
        assert!(stale.backup_tasks_to(&archive).is_err());
        assert!(!archive.exists());
        let mut task_writer =
            Connection::open(scratch.0.join("history.sqlite.workspace.sqlite")).unwrap();
        task_writer
            .execute_batch("PRAGMA journal_mode=WAL")
            .unwrap();
        let uncommitted = task_writer.transaction().unwrap();
        uncommitted
            .execute(
                "UPDATE agenturm_saved_tasks SET title='New title' WHERE id=?1",
                [task.id],
            )
            .unwrap();
        ledger.backup_tasks_to(&archive).unwrap();
        uncommitted.commit().unwrap();
        let next = scratch.0.join("next.sqlite");
        ledger.backup_tasks_to(&next).unwrap();
        let contents = fs::read(&archive).unwrap();
        assert!(
            !contents
                .windows(b"OBSOLETE_PRIVATE_TASK_NOTE".len())
                .any(|part| part == b"OBSOLETE_PRIVATE_TASK_NOTE")
        );
        for (path, expected_title) in [(&archive, "Committed title"), (&next, "New title")] {
            let copy = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let (binding, title, note): (Vec<u8>, String, String) = copy
                .query_row(
                    "SELECT history_binding, title, note FROM agenturm_saved_tasks",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(binding, ledger.backup_binding());
            assert_eq!(title, expected_title);
            assert_eq!(note, "Keep this task note");
            for (table, expected) in [
                ("agenturm_saved_tasks", 1),
                ("agenturm_saved_handoffs", 1),
                ("agenturm_seen_requests", 0),
            ] {
                let count: i64 = copy
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(count, expected);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            for path in [&archive, &next] {
                let metadata = fs::metadata(path).unwrap();
                assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
                assert_eq!(metadata.nlink(), 1);
            }
        }
        assert_no_staging_directories(&scratch.0);
        let key = (second, "request".to_owned(), 0);
        assert!(
            ledger
                .seen_requests(std::slice::from_ref(&key))
                .unwrap()
                .contains(&key)
        );
    }

    #[cfg(unix)]
    #[test]
    fn task_archive_refuses_unsafe_destinations_and_keeps_ledger_usable() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let scratch = scratch();
        let history = scratch.0.join("history.sqlite");
        let _writer = Store::open_collector(&history).unwrap();
        let ledger = WorkspaceLedger::open(&history).unwrap();
        let task = ledger
            .create_task(None, "Keep this task", "Private note")
            .unwrap();

        let existing = scratch.0.join("existing.sqlite");
        fs::write(&existing, b"existing archive").unwrap();
        assert!(matches!(
            ledger.backup_tasks_to(&existing),
            Err(BackupError::DestinationExists)
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"existing archive");

        let link = scratch.0.join("link.sqlite");
        symlink(&existing, &link).unwrap();
        assert!(matches!(
            ledger.backup_tasks_to(&link),
            Err(BackupError::DestinationExists)
        ));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());

        let stale_sidecar = scratch.0.join("fresh.sqlite-wal");
        fs::write(&stale_sidecar, b"stale wal").unwrap();
        assert!(matches!(
            ledger.backup_tasks_to(scratch.0.join("fresh.sqlite")),
            Err(BackupError::DestinationExists)
        ));
        assert!(!scratch.0.join("fresh.sqlite").exists());

        let alias = history.clone();
        assert!(matches!(
            ledger.backup_tasks_to(&alias),
            Err(BackupError::DestinationExists)
        ));

        let readonly = scratch.0.join("readonly");
        fs::create_dir(&readonly).unwrap();
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(
            ledger
                .backup_tasks_to(readonly.join("tasks.sqlite"))
                .is_err()
        );
        assert!(!readonly.join("tasks.sqlite").exists());
        assert_no_staging_directories(&readonly);
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();

        assert_no_staging_directories(&scratch.0);
        let reader = Store::open_read_only(&history).unwrap();
        reader.check_history_integrity().unwrap();
        assert_eq!(
            WorkspaceLedger::open(&history)
                .unwrap()
                .list_tasks(10, None)
                .unwrap()
                .items,
            [task]
        );
        let next = ledger
            .create_task(None, "Ledger still writable", "")
            .unwrap();
        assert_eq!(
            WorkspaceLedger::open(&history)
                .unwrap()
                .list_tasks(10, None)
                .unwrap()
                .items
                .first()
                .unwrap()
                .id,
            next.id
        );
        assert_no_staging_directories(&scratch.0);
    }

    #[test]
    fn a_copied_bundle_restores_active_workbench_and_reviews_beside_history() {
        let scratch = scratch();
        let db = scratch.0.join("live.sqlite");
        let mut collector = Store::open_collector(&db).unwrap();
        let first = seed(&mut collector, "harness.pi", "first");
        let second = seed(&mut collector, "harness.kiro", "second");
        let workspace = WorkspaceLedger::open(&db).unwrap();
        let task = workspace
            .create_task(Some(&first), "Keep this task", "Local note")
            .unwrap();
        assert!(workspace.link_task(task.id, &second).unwrap());
        let git = WorkspaceGitSnapshot {
            repository_root: scratch.0.display().to_string(),
            branch: Some("main".into()),
            head_commit: Some("a".repeat(40)),
            staged_changes: 1,
            unstaged_changes: 2,
            untracked_files: 3,
            captured_at_unix_ns: 123,
        };
        let diff = WorkspaceGitDiff {
            staged: "+Current private patch\n".into(),
            unstaged: String::new(),
        };
        workspace
            .save_task_workspace_capture_if_current(task.id, &git, Some(&diff), Some(2))
            .unwrap()
            .unwrap();
        let task = workspace.task(task.id).unwrap().unwrap();
        assert_eq!(task.revision, 3);
        let handoff = workspace
            .create_handoff(&first, &second, "Look at this turn")
            .unwrap();
        assert!(workspace.mark_request_seen(&second, "request", 0).unwrap());
        let reviewed = ReviewKey {
            harness_id: first.harness_id.clone(),
            session_id: first.session_id.clone(),
        };
        let version = ReviewVersion {
            receipt_sequence: 1,
            retained_observations: 1,
            read_incarnation: None,
        };
        let review = ReviewLedger::open(&db).unwrap();
        assert!(review.mark_reviewed(&reviewed, version, 2.into()).unwrap());
        review
            .save_decision_note(&reviewed, version, 2.into(), "Retain this decision")
            .unwrap();
        let scope =
            ContentGrantScope::new(first.harness_id.clone(), ContentKind::PiUserText, [9; 32]);
        collector.grant_content(&scope).unwrap();

        // The local sidecar can still have state for a replaced history.
        // Those private notes must be absent even from archived free pages.
        let obsolete_note = "OBSOLETE_HISTORY_NOTE_MUST_NOT_LEAVE_THIS_DATABASE";
        let live_sidecar =
            Connection::open(scratch.0.join("live.sqlite.workspace.sqlite")).unwrap();
        live_sidecar.execute(
            "INSERT INTO agenturm_saved_tasks (history_binding, title, note) VALUES (?1, 'Obsolete', ?2)",
            params![[4_u8; 32], obsolete_note],
        ).unwrap();
        let obsolete_id = live_sidecar.last_insert_rowid();
        live_sidecar
            .execute(
                "INSERT INTO agenturm_task_briefs (task_id, brief_json) VALUES (?1, ?2)",
                params![
                    obsolete_id,
                    serde_json::json!({"intent":obsolete_note}).to_string()
                ],
            )
            .unwrap();
        live_sidecar.execute(
            "INSERT INTO agenturm_task_decisions (task_id, kind, text, rationale, scope, created_at_unix_ns)
             VALUES (?1, 'accepted', ?2, '', '', 1)",
            params![obsolete_id, obsolete_note],
        ).unwrap();
        live_sidecar.execute(
            "INSERT INTO agenturm_task_git_snapshots
             (task_id, repository_root, staged_changes, unstaged_changes, untracked_files, captured_at_unix_ns)
             VALUES (?1, '/obsolete', 1, 0, 0, 1)",
            [obsolete_id],
        ).unwrap();
        let obsolete_patch = "OBSOLETE_GIT_PATCH_MUST_NOT_LEAVE_THIS_DATABASE";
        live_sidecar.execute(
            "INSERT INTO agenturm_task_git_diffs (task_id, staged, unstaged) VALUES (?1, ?2, '')",
            params![obsolete_id, obsolete_patch],
        ).unwrap();
        drop(live_sidecar);
        let review_sidecar =
            Connection::open(scratch.0.join("live.sqlite.reviews.sqlite")).unwrap();
        review_sidecar
            .execute(
                "INSERT INTO agenturm_review_notes
                 (history_binding, source_id, session_id, receipt_sequence, retained_observations,
                  snapshot_id, note, note_digest)
             VALUES (?1, 'harness.pi', 'first', 1, 1, 2, ?2, ?3)",
                params![[4_u8; 32], obsolete_note, [5_u8; 32]],
            )
            .unwrap();
        drop(review_sidecar);

        let archive = scratch.0.join("archive");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        for kind in [Sidecar::Workspace, Sidecar::Review] {
            let bytes = fs::read(archive.join(kind.filename())).unwrap();
            assert!(
                !bytes
                    .windows(obsolete_note.len())
                    .any(|bytes| bytes == obsolete_note.as_bytes())
            );
            assert!(
                !bytes
                    .windows(obsolete_patch.len())
                    .any(|bytes| bytes == obsolete_patch.as_bytes())
            );
        }
        let copied = scratch.0.join("copied");
        fs::create_dir(&copied).unwrap();
        for entry in fs::read_dir(&archive).unwrap() {
            let entry = entry.unwrap();
            fs::copy(entry.path(), copied.join(entry.file_name())).unwrap();
        }
        let restored_directory = scratch.0.join("restored");
        Store::restore_workspace_bundle(&copied, &restored_directory).unwrap();
        let restored_db = restored_directory.join(HISTORY);
        let restored = Store::open_collector(&restored_db).unwrap();
        assert_eq!(
            restored.observations().unwrap(),
            collector.observations().unwrap()
        );
        assert!(restored.current_content_grant(&scope).unwrap().is_none());
        assert!(collector.current_content_grant(&scope).unwrap().is_some());
        let restored_workspace = WorkspaceLedger::open(&restored_db).unwrap();
        assert_eq!(
            restored_workspace
                .list_tasks(10, None)
                .unwrap()
                .items
                .as_slice(),
            std::slice::from_ref(&task),
        );
        assert_eq!(
            restored_workspace.task_links(task.id, 10).unwrap(),
            [second.clone(), first]
        );
        assert_eq!(
            restored_workspace.task_workspace_snapshot(task.id).unwrap(),
            Some(git)
        );
        assert!(
            restored_workspace
                .task_handoff(task.id)
                .unwrap()
                .unwrap()
                .git_diff
                .is_none()
        );
        assert!(
            restored_workspace
                .task_handoff_with_git_diff(task.id, true)
                .unwrap()
                .unwrap()
                .git_diff
                .as_ref()
                == Some(&diff)
        );
        assert_eq!(
            restored_workspace.list_handoffs(10, None).unwrap().items,
            [handoff]
        );
        let seen = (second, "request".into(), 0);
        assert!(
            restored_workspace
                .seen_requests(std::slice::from_ref(&seen))
                .unwrap()
                .contains(&seen)
        );
        let restored_review = ReviewLedger::open(&restored_db).unwrap();
        assert_eq!(
            restored_review
                .reviewed(std::slice::from_ref(&reviewed))
                .unwrap()[&reviewed],
            version
        );
        let restored_session_page = Store::open_read_only(&restored_db)
            .unwrap()
            .query_sessions(&crate::SessionQuery::latest(2))
            .unwrap();
        assert!(
            restored_review
                .reviewed_in(
                    std::slice::from_ref(&reviewed),
                    restored_session_page.snapshot_id.incarnation(),
                )
                .unwrap()
                .is_empty()
        );
        let decisions = restored_review.decision_notes(&reviewed).unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].note, "Retain this decision");
        assert_eq!(decisions[0].version, version);
        assert!(matches!(
            Store::restore_workspace_bundle(&copied, &restored_directory),
            Err(BackupError::DestinationExists)
        ));
    }

    #[test]
    fn a_history_without_sidecars_restores_and_a_missing_declared_file_is_rejected() {
        let scratch = scratch();
        let db = scratch.0.join("live.sqlite");
        drop(Store::open_collector(&db).unwrap());
        let archive = scratch.0.join("archive");
        let restored = scratch.0.join("restored");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        Store::restore_workspace_bundle(&archive, &restored).unwrap();
        assert!(restored.join(HISTORY).is_file());
        assert!(!restored.join(Sidecar::Workspace.filename()).exists());
        assert!(!restored.join(Sidecar::Review.filename()).exists());
        fs::write(archive.join(MANIFEST), format!("{MAGIC}\n1\n0\n")).unwrap();
        let denied = scratch.0.join("denied");
        assert!(Store::restore_workspace_bundle(&archive, &denied).is_err());
        assert!(!denied.exists());
    }

    #[test]
    fn a_version_one_review_ledger_restores_its_marks() {
        let scratch = scratch();
        let db = scratch.0.join("live.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let anchor = seed(&mut store, "harness.pi", "session");
        let key = ReviewKey {
            harness_id: anchor.harness_id,
            session_id: anchor.session_id,
        };
        let version = ReviewVersion {
            receipt_sequence: 1,
            retained_observations: 1,
            read_incarnation: None,
        };
        ReviewLedger::open(&db)
            .unwrap()
            .mark_reviewed(&key, version, 1.into())
            .unwrap();
        let archive = scratch.0.join("archive");
        let restored = scratch.0.join("restored");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        Store::restore_workspace_bundle(&archive, &restored).unwrap();
        let review = ReviewLedger::open(restored.join(HISTORY)).unwrap();
        assert_eq!(
            review.reviewed(std::slice::from_ref(&key)).unwrap()[&key],
            version
        );
        assert!(review.decision_notes(&key).unwrap().is_empty());
    }

    #[test]
    fn version_ten_history_can_be_backed_up_and_read_before_migration() {
        let scratch = scratch();
        let db = scratch.0.join("old.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        seed(&mut store, "harness.pi", "session");
        let original = store.observation_page(4).unwrap();
        store
            .connection
            .execute_batch(
                "DROP TABLE agenturm_native_attention_events; DROP TABLE agenturm_native_attention_senders;
                 DROP INDEX agenturm_metric_descriptions_by_series;
                 ALTER TABLE agenturm_history_batches DROP COLUMN admitted_at_unix_ns;
                 DROP INDEX agenturm_metric_series_points;
                 DROP INDEX agenturm_usage_history_by_time;
                 DROP TABLE agenturm_content_grants;
                 DROP TABLE agenturm_content_cursor_proofs;
                 DROP INDEX agenturm_observations_by_trace;
                 DROP TABLE agenturm_eval_details;
                 DROP TABLE agenturm_eval_detail_admissions;
                 DROP TABLE agenturm_eval_outcomes;
                 DROP TABLE agenturm_telemetry_payloads;",
            )
            .unwrap();
        crate::content_grant::create_schema(&store.connection, 9).unwrap();
        crate::history_read::drop_indexes(&store.connection);
        store
            .connection
            .execute(
                "UPDATE agenturm_store_meta SET value = ?1 WHERE key = 'format'",
                [crate::STORE_MARKER_V10],
            )
            .unwrap();
        store
            .connection
            .pragma_update(None, "user_version", 10)
            .unwrap();
        drop(store);

        let archive = scratch.0.join("archive");
        let restored = scratch.0.join("restored");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        Store::restore_workspace_bundle(&archive, &restored).unwrap();
        let restored = restored.join(HISTORY);
        let reader = Store::open_read_only(&restored).unwrap();
        let branched = reader.observation_page(4).unwrap();
        assert_eq!(branched.observations, original.observations);
        assert_eq!(branched.has_more, original.has_more);
        assert_eq!(
            branched.snapshot_id.watermark(),
            original.snapshot_id.watermark()
        );
        assert_ne!(
            branched.snapshot_id.incarnation(),
            original.snapshot_id.incarnation()
        );
        drop(reader);
        let writer = Store::open_collector(&restored).unwrap();
        assert_eq!(writer.observation_page(4).unwrap(), branched);
    }

    #[cfg(unix)]
    #[test]
    fn bundle_backup_and_restore_refuse_unsafe_destinations_and_preserve_live_history() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

        let scratch = scratch();
        let db = scratch.0.join("live.sqlite");
        let _writer = Store::open_collector(&db).unwrap();
        let workspace = WorkspaceLedger::open(&db).unwrap();
        let task = workspace
            .create_task(None, "Live task", "Keep the live note")
            .unwrap();

        let existing = scratch.0.join("existing");
        fs::create_dir(&existing).unwrap();
        fs::write(existing.join("sentinel"), b"existing").unwrap();
        assert!(matches!(
            Store::backup_workspace_bundle(&db, &existing),
            Err(BackupError::DestinationExists)
        ));
        assert_eq!(fs::read(existing.join("sentinel")).unwrap(), b"existing");
        assert_eq!(
            fs::read_dir(&existing).unwrap().count(),
            1,
            "failed backup must not add files to an existing directory"
        );

        let link = scratch.0.join("link");
        symlink(&existing, &link).unwrap();
        assert!(matches!(
            Store::backup_workspace_bundle(&db, &link),
            Err(BackupError::DestinationExists)
        ));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(existing.join("sentinel")).unwrap(), b"existing");
        assert_no_staging_directories(&scratch.0);

        let readonly = scratch.0.join("readonly");
        fs::create_dir(&readonly).unwrap();
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(Store::backup_workspace_bundle(&db, readonly.join("archive")).is_err());
        assert!(!readonly.join("archive").exists());
        assert_no_staging_directories(&readonly);
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();

        let archive = scratch.0.join("archive");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        let archive_dir = fs::metadata(&archive).unwrap();
        assert_eq!(archive_dir.permissions().mode() & 0o777, 0o700);
        for name in [HISTORY, MANIFEST, Sidecar::Workspace.filename()] {
            let metadata = fs::metadata(archive.join(name)).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            assert_eq!(metadata.nlink(), 1);
        }

        assert!(matches!(
            Store::restore_workspace_bundle(&archive, &existing),
            Err(BackupError::DestinationExists)
        ));
        assert_eq!(fs::read(existing.join("sentinel")).unwrap(), b"existing");

        let restore_link = scratch.0.join("restore-link");
        symlink(&existing, &restore_link).unwrap();
        assert!(matches!(
            Store::restore_workspace_bundle(&archive, &restore_link),
            Err(BackupError::DestinationExists)
        ));
        assert!(fs::symlink_metadata(&restore_link).unwrap().is_symlink());

        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o500)).unwrap();
        assert!(Store::restore_workspace_bundle(&archive, readonly.join("restored")).is_err());
        assert!(!readonly.join("restored").exists());
        assert_no_staging_directories(&readonly);
        fs::set_permissions(&readonly, fs::Permissions::from_mode(0o700)).unwrap();
        assert_no_staging_directories(&scratch.0);

        let reader = Store::open_read_only(&db).unwrap();
        reader.check_history_integrity().unwrap();
        assert_eq!(
            WorkspaceLedger::open(&db)
                .unwrap()
                .list_tasks(10, None)
                .unwrap()
                .items,
            [task]
        );
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_corrupt_truncated_and_symlinked_archives_without_touching_live_history() {
        use std::os::unix::fs::symlink;

        let scratch = scratch();
        let db = scratch.0.join("live.sqlite");
        let mut collector = Store::open_collector(&db).unwrap();
        let first = seed(&mut collector, "harness.pi", "session");
        let task = WorkspaceLedger::open(&db)
            .unwrap()
            .create_task(Some(&first), "Survives failed restore", "Private note")
            .unwrap();
        let archive = scratch.0.join("archive");
        Store::backup_workspace_bundle(&db, &archive).unwrap();

        let symlinked = scratch.0.join("symlinked");
        copy_archive(&archive, &symlinked);
        fs::remove_file(symlinked.join(HISTORY)).unwrap();
        symlink(archive.join(HISTORY), symlinked.join(HISTORY)).unwrap();
        let destination = scratch.0.join("restored-symlink");
        assert!(matches!(
            Store::restore_workspace_bundle(&symlinked, &destination),
            Err(BackupError::InvalidBundle)
        ));
        assert!(!destination.exists());
        assert_no_staging_directories(&scratch.0);

        let truncated = scratch.0.join("truncated");
        copy_archive(&archive, &truncated);
        fs::OpenOptions::new()
            .write(true)
            .open(truncated.join(HISTORY))
            .unwrap()
            .set_len(100)
            .unwrap();
        let destination = scratch.0.join("restored-truncated");
        assert!(Store::restore_workspace_bundle(&truncated, &destination).is_err());
        assert!(!destination.exists());
        assert_no_staging_directories(&scratch.0);

        let corrupt_sidecar = scratch.0.join("corrupt-sidecar");
        copy_archive(&archive, &corrupt_sidecar);
        fs::write(
            corrupt_sidecar.join(Sidecar::Workspace.filename()),
            b"not a SQLite database",
        )
        .unwrap();
        let destination = scratch.0.join("restored-corrupt-sidecar");
        assert!(Store::restore_workspace_bundle(&corrupt_sidecar, &destination).is_err());
        assert!(!destination.exists());
        assert_no_staging_directories(&scratch.0);

        let corrupt_manifest = scratch.0.join("corrupt-manifest");
        copy_archive(&archive, &corrupt_manifest);
        fs::write(corrupt_manifest.join(MANIFEST), b"not a manifest").unwrap();
        let destination = scratch.0.join("restored-corrupt-manifest");
        assert!(matches!(
            Store::restore_workspace_bundle(&corrupt_manifest, &destination),
            Err(BackupError::InvalidBundle)
        ));
        assert!(!destination.exists());
        assert_no_staging_directories(&scratch.0);

        let symlinked_sidecar = scratch.0.join("symlinked-sidecar");
        copy_archive(&archive, &symlinked_sidecar);
        fs::remove_file(symlinked_sidecar.join(Sidecar::Workspace.filename())).unwrap();
        symlink(
            archive.join(Sidecar::Workspace.filename()),
            symlinked_sidecar.join(Sidecar::Workspace.filename()),
        )
        .unwrap();
        let destination = scratch.0.join("restored-symlinked-sidecar");
        assert!(matches!(
            Store::restore_workspace_bundle(&symlinked_sidecar, &destination),
            Err(BackupError::InvalidBundle)
        ));
        assert!(!destination.exists());
        assert_no_staging_directories(&scratch.0);

        let live = Store::open_read_only(&db).unwrap();
        live.check_history_integrity().unwrap();
        assert_eq!(live.observations().unwrap().len(), 1);
        assert_eq!(
            WorkspaceLedger::open(&db)
                .unwrap()
                .list_tasks(10, None)
                .unwrap()
                .items,
            [task]
        );
    }

    fn seed(store: &mut Store, source: &str, session: &str) -> WorkspaceAnchor {
        let batch = ObservationBatch::new_deterministic(
            source,
            None,
            "cursor",
            vec![StoredObservation {
                event_id: "request".into(),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some(session.into()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            }],
        )
        .unwrap();
        store.commit_batch(&batch).unwrap();
        WorkspaceAnchor {
            harness_id: ExtensionId::parse(source).unwrap(),
            session_id: session.into(),
            worker_id: None,
            turn_id: None,
        }
    }
}
