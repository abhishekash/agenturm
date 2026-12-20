//! Explicit compact-v4 workspace backup and restore.

use super::{
    ARCHIVE_BINDING, HISTORY, MANIFEST, Result, Sidecar, copy_optional, private_file,
    read_manifest, validate_archive_database, with_private_destination,
};
use crate::{CompactCapability, CompactStore, StoreError, WorkspaceLedger, review_ledger};
use agenturm_kernel::ExtensionId;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::io::{ErrorKind, Write};
use std::path::Path;

pub(super) fn backup_workspace_bundle_v4(history_path: &Path, destination: &Path) -> Result<()> {
    let history_path = history_path.canonicalize()?;
    require_compact_v4(&history_path)?;
    let history = Connection::open_with_flags(
        &history_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let workspace = WorkspaceLedger::open(&history_path).map_err(super::sidecar_error)?;
    let review = review_ledger::ReviewLedger::open(&history_path).map_err(super::sidecar_error)?;

    with_private_destination(destination, |staging| {
        // Keep the sidecar-before-history ordering so their acknowledged
        // history cannot come from a future main snapshot.
        let has_workspace = copy_optional(
            workspace.open_for_backup().map_err(super::sidecar_error)?,
            staging,
            Sidecar::Workspace,
            workspace.backup_binding(),
            ARCHIVE_BINDING,
            false,
        )?;
        let has_review = copy_optional(
            review.open_for_backup().map_err(super::sidecar_error)?,
            staging,
            Sidecar::Review,
            review.backup_binding(),
            ARCHIVE_BINDING,
            false,
        )?;

        write_compact_snapshot(&history, &staging.join(HISTORY))?;
        if WorkspaceLedger::open(&history_path)
            .map_err(super::sidecar_error)?
            .backup_binding()
            != workspace.backup_binding()
            || review_ledger::ReviewLedger::open(&history_path)
                .map_err(super::sidecar_error)?
                .backup_binding()
                != review.backup_binding()
        {
            return Err(super::BackupError::InvalidSnapshot);
        }

        let mut manifest = private_file(&staging.join(MANIFEST))?;
        writeln!(
            manifest,
            "{}\n{}\n{}",
            super::MAGIC,
            u8::from(has_workspace),
            u8::from(has_review)
        )?;
        manifest.sync_all()?;
        Ok(())
    })
}

pub(super) fn restore_workspace_bundle_v4(archive: &Path, destination: &Path) -> Result<()> {
    let archive = archive.canonicalize()?;
    let manifest = read_manifest(&archive)?;
    let history_path = archive.join(HISTORY);
    validate_archive_database(&history_path)?;
    require_compact_v4(&history_path)?;
    let history = Connection::open_with_flags(
        &history_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;

    with_private_destination(destination, |staging| {
        let restored_history = staging.join(HISTORY);
        write_compact_snapshot(&history, &restored_history)?;

        for (present, kind) in manifest
            .into_iter()
            .zip([Sidecar::Workspace, Sidecar::Review])
        {
            let path = archive.join(kind.filename());
            if !present {
                match path.symlink_metadata() {
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Ok(_) => return Err(super::BackupError::InvalidBundle),
                    Err(error) => return Err(error.into()),
                }
            }
            validate_archive_database(&path)?;
            let binding = match kind {
                Sidecar::Workspace => WorkspaceLedger::open(&restored_history)
                    .map_err(super::sidecar_error)?
                    .backup_binding(),
                Sidecar::Review => review_ledger::ReviewLedger::open(&restored_history)
                    .map_err(super::sidecar_error)?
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
                return Err(super::BackupError::InvalidBundle);
            }
        }
        Ok(())
    })
}

fn require_compact_v4(path: &Path) -> Result<CompactStore> {
    let store = CompactStore::open_existing(path)?;
    if !store
        .available_capabilities()
        .contains(&CompactCapability::ExactEvidenceLocators)
    {
        return Err(StoreError::Invalid("backup requires a compact-v4 history").into());
    }
    Ok(store)
}

fn write_compact_snapshot(source: &Connection, destination: &Path) -> Result<()> {
    let file = private_file(destination)?;
    let mut snapshot = Connection::open_with_flags(
        destination,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    super::super::copy_committed_snapshot(source, &mut snapshot)?;

    disable_compact_backup_grants(&snapshot)?;
    {
        let transaction = snapshot.transaction()?;
        crate::retention::renew_read_incarnation(&transaction)?;
        transaction.commit()?;
    }

    // Compact stores require WAL even when all committed pages have been
    // copied into this standalone snapshot. Closing the final connection
    // checkpoints and removes transient WAL sidecars without changing mode.
    let mode: String = snapshot.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(super::BackupError::InvalidSnapshot);
    }
    snapshot.close().map_err(|(_, error)| error)?;

    let verified = require_compact_v4(destination)?;
    verified.check_integrity()?;
    drop(verified);
    file.sync_all()?;
    Ok(())
}

fn disable_compact_backup_grants(connection: &Connection) -> Result<()> {
    // The legacy backup hook is limited to schema <= 35. Reuse the compact
    // revocation operation, selecting one source at a time to keep this scan
    // bounded while disabling every enabled compact grant.
    loop {
        let source_id: Option<String> = connection
            .query_row(
                "SELECT source_id FROM agenturm_content_grants
                 WHERE enabled = 1 ORDER BY source_id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(source_id) = source_id else {
            return Ok(());
        };
        let source_id = ExtensionId::parse(&source_id)
            .map_err(|_| StoreError::Invalid("compact store contains an invalid grant source"))?;
        crate::v2_projections::revoke_source_content(connection, &source_id)?;
    }
}
