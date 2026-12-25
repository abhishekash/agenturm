//! Offline physical compaction for Agenturm V2 local histories.
//!
//! Compaction reclaims SQLite free pages left by retention and other logical
//! cleanup. It requires a supported local Linux or macOS history, an exclusive
//! cooperative writer lease and exclusive SQLite access, owner-only file
//! permissions and enough free space for a private staging snapshot and a
//! compacted candidate. The compacted candidate is checked for SQLite
//! integrity, semantic logical equivalence and owner-only permissions before
//! cutover; SQLite's transactional backup applies it to the original file so
//! failures leave the prior logical history recoverable at every point.
//!
//! Staging directories are scoped to a canonical database identity (path,
//! device and inode) and carry an owner-only identity marker. Crash recovery
//! only removes validated stale staging for the same database; unrelated or
//! unmarked directories and other databases' staging are preserved. Free-space
//! preflight is a peak bound rather than a single-copy estimate: actual
//! compaction covers a full candidate copy, SQLite VACUUM temporary storage,
//! existing WAL plus appended compacted WAL and main-file growth during
//! checkpoint while the candidate still exists, sidecars and a safety margin;
//! dry-run additionally covers the source snapshot copy under the temporary
//! directory whose filesystem capacity is measured. Dry-run projected
//! after-bytes are a conservative bound that keeps pre-existing WAL, SHM and
//! rollback journal sidecars instead of assuming they will be removed.
//!
//! Compaction is not secure erasure. Reorganized pages may leave old bytes in
//! filesystem snapshots, copies, storage media or existing backups, and this
//! operation never deletes or overwrites backups.

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

/// Versioned JSON contract for `agenturm storage compact`.
pub const COMPACTION_SCHEMA: &str = "agenturm-storage-v2-compaction/1";

/// Fixed disclosure included in every report.
pub const COMPACTION_NOTE: &str = "Compaction reorganizes SQLite pages to reclaim free space. It is not secure erasure: old bytes may remain in storage media, snapshots, copies or backups. Existing backups are never overwritten or removed.";

/// Fixed disclosure for dry-run projection semantics.
pub const DRY_RUN_PROJECTION_NOTE: &str = "Dry-run after bytes are a conservative projection: pre-existing WAL, SHM, rollback journal and other sidecars are retained in the projected footprint rather than assumed to be removed, so actual reclamation may be larger. Dry-run free-space preflight measures the temporary staging filesystem, not the database directory.";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStatus {
    Ok,
    Missing,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CompactionFootprint {
    pub main_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub journal_bytes: u64,
    pub other_sidecar_bytes: u64,
    pub total_bytes: u64,
}

/// Free-space preflight status. `required_bytes` is a conservative peak bound
/// covering source/candidate/snapshot copies, SQLite VACUUM temporary storage,
/// cutover WAL frames, sidecars and a safety margin. Dry-run measures the
/// temporary staging filesystem where its snapshot and candidate are written.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CompactionSpaceStatus {
    pub required_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub sufficient: Option<bool>,
    pub reason: Option<String>,
}

impl CompactionSpaceStatus {
    pub(crate) fn unavailable(reason: &str) -> Self {
        Self {
            required_bytes: None,
            available_bytes: None,
            sufficient: None,
            reason: Some(reason.to_owned()),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CompactionPageStatus {
    pub page_size: u64,
    pub page_count: u64,
    pub free_pages: u64,
    pub used_pages: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CompactionReport {
    pub schema: &'static str,
    pub status: CompactionStatus,
    pub dry_run: bool,
    pub reason: Option<String>,
    pub supported_local_mode: bool,
    pub active_exclusion_verified: Option<bool>,
    pub owner_only_permissions: Option<bool>,
    pub free_space: CompactionSpaceStatus,
    pub before: Option<CompactionFootprint>,
    pub after: Option<CompactionFootprint>,
    pub after_projected: bool,
    pub projection_note: Option<&'static str>,
    pub reclaimed_bytes: Option<u64>,
    pub pages_before: Option<CompactionPageStatus>,
    pub pages_after: Option<CompactionPageStatus>,
    pub integrity_verified: Option<bool>,
    pub logical_equivalence_verified: Option<bool>,
    pub note: &'static str,
}

impl CompactionReport {
    fn new(dry_run: bool) -> Self {
        Self {
            schema: COMPACTION_SCHEMA,
            status: CompactionStatus::Error,
            dry_run,
            reason: None,
            supported_local_mode: false,
            active_exclusion_verified: None,
            owner_only_permissions: None,
            free_space: CompactionSpaceStatus::unavailable("free space was not checked"),
            before: None,
            after: None,
            after_projected: false,
            projection_note: None,
            reclaimed_bytes: None,
            pages_before: None,
            pages_after: None,
            integrity_verified: None,
            logical_equivalence_verified: None,
            note: COMPACTION_NOTE,
        }
    }
}

/// Fault points used by deterministic interruption tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FaultPoint {
    AfterSnapshotCopy,
    DuringCandidateBackup,
    AfterCandidateBuilt,
    AfterCandidateVerified,
    BeforeCutover,
    DuringCutover,
    AfterCutoverCommit,
    AfterCutover,
}

/// Compacts one local history path. `dry_run` performs the same validation,
/// candidate build and verification work in a private temporary directory
/// without acquiring or writing any caller state.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn compact_database(path: &Path, dry_run: bool) -> CompactionReport {
    platform::compact_database(path, dry_run, None)
}

#[derive(Default, Serialize)]
pub struct BudgetDecision {
    pub budget_bytes: Option<u64>,
    pub skipped: Option<&'static str>,
    pub remaining_overage_bytes: Option<u64>,
}

/// A scheduler can invoke this offline without granting permission to expire history.
pub fn compact_if_over_budget(path: &Path, dry_run: bool) -> (CompactionReport, BudgetDecision) {
    let mut decision = BudgetDecision::default();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let report = platform::compact_database(path, dry_run, Some(&mut decision));
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let report = compact_database(path, dry_run);
    if report.status == CompactionStatus::Ok
        && let (Some(limit), Some(after)) = (decision.budget_bytes, report.after.as_ref())
    {
        decision.remaining_overage_bytes = Some(after.total_bytes.saturating_sub(limit));
    }
    (report, decision)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn compact_database(path: &Path, dry_run: bool) -> CompactionReport {
    let _ = path;
    let mut report = CompactionReport::new(dry_run);
    report.reason = Some("offline compaction is supported only on Linux and macOS".to_owned());
    report
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod platform {
    use super::{
        CompactionFootprint, CompactionPageStatus, CompactionReport, CompactionStatus,
        DRY_RUN_PROJECTION_NOTE, FaultPoint, LogicalDigest, logical_digest, test_faults,
        verify_database_integrity,
    };
    use crate::{Store, StoreError};
    use agenturm_storage_lease::WriterLease;
    use rusqlite::backup::{Backup, StepResult};
    use rusqlite::{Connection, ErrorCode, OpenFlags};
    use sha2::{Digest, Sha256};
    use std::ffi::OsString;
    use std::fs::{self, Metadata, OpenOptions};
    use std::io::{self, ErrorKind, Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const OTHER_SIDECARS: [(&str, &str); 12] = [
        ("workspace_ledger", ".workspace.sqlite"),
        ("workspace_ledger_wal", ".workspace.sqlite-wal"),
        ("workspace_ledger_shm", ".workspace.sqlite-shm"),
        ("workspace_ledger_journal", ".workspace.sqlite-journal"),
        ("review_ledger", ".reviews.sqlite"),
        ("review_ledger_wal", ".reviews.sqlite-wal"),
        ("review_ledger_shm", ".reviews.sqlite-shm"),
        ("review_ledger_journal", ".reviews.sqlite-journal"),
        ("desktop_attention_ledger", ".desktop-attention.sqlite"),
        (
            "desktop_attention_ledger_wal",
            ".desktop-attention.sqlite-wal",
        ),
        (
            "desktop_attention_ledger_shm",
            ".desktop-attention.sqlite-shm",
        ),
        (
            "desktop_attention_ledger_journal",
            ".desktop-attention.sqlite-journal",
        ),
    ];
    const SNAPSHOT_ATTEMPTS: usize = 3;
    const SNAPSHOT_CHUNK_BYTES: usize = 1024 * 1024;
    const PAGES_PER_STEP: i32 = 128;
    const STAGING_NAME_PREFIX: &str = ".agenturm-compact-";
    const STAGING_MARKER: &str = "owner";
    const DRY_RUN_PREFIX: &str = "agenturm-storage-compact-";

    static PRIVATE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Copy, Debug)]
    struct Failure {
        status: CompactionStatus,
        reason: &'static str,
    }

    impl Failure {
        fn error(reason: &'static str) -> Self {
            Self {
                status: CompactionStatus::Error,
                reason,
            }
        }

        fn busy(reason: &'static str) -> Self {
            Self::error(reason)
        }

        fn missing() -> Self {
            Self {
                status: CompactionStatus::Missing,
                reason: "database path does not exist",
            }
        }
    }

    pub(super) fn compact_database(
        path: &Path,
        dry_run: bool,
        budget: Option<&mut super::BudgetDecision>,
    ) -> CompactionReport {
        let mut report = CompactionReport::new(dry_run);
        report.supported_local_mode = true;
        match execute(path, dry_run, &mut report, budget) {
            Ok(()) => {
                report.status = CompactionStatus::Ok;
                report.reason = None;
            }
            Err(failure) => {
                report.status = failure.status;
                report.reason = Some(failure.reason.to_owned());
            }
        }
        report
    }

    fn skip_compaction(
        db: &Connection,
        before: &CompactionFootprint,
        report: &mut CompactionReport,
        budget: &mut super::BudgetDecision,
    ) -> Result<bool, Failure> {
        use crate::storage_profile::{STORAGE_PREFERENCES_METADATA_KEY, StorageProfile};
        use rusqlite::OptionalExtension;
        validate_history(db)?;
        let encoded: Option<String> = db
            .query_row(
                "SELECT value FROM agenturm_store_meta WHERE key = ?1",
                [STORAGE_PREFERENCES_METADATA_KEY],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| Failure::error("saved storage preference is unavailable"))?;
        let profile = encoded
            .as_deref()
            .map(StorageProfile::from_json)
            .transpose()
            .map_err(|_| Failure::error("invalid saved storage preference"))?;
        budget.budget_bytes = profile.and_then(|p| p.effective().max_bytes.value);
        let pages = read_pages(db)?;
        budget.skipped = match budget.budget_bytes {
            None => Some("no_finite_saved_budget"),
            Some(limit) if before.total_bytes <= limit => Some("within_budget"),
            Some(_) if pages.free_pages == 0 => Some("no_free_pages"),
            Some(_) => return Ok(false),
        };
        report.pages_before = Some(pages.clone());
        report.pages_after = Some(pages);
        report.after = Some(before.clone());
        report.reclaimed_bytes = Some(0);
        Ok(true)
    }

    fn execute(
        path: &Path,
        dry_run: bool,
        report: &mut CompactionReport,
        budget: Option<&mut super::BudgetDecision>,
    ) -> Result<(), Failure> {
        let absolute = std::path::absolute(path)
            .map_err(|_| Failure::error("database path could not be resolved"))?;
        let metadata = match fs::symlink_metadata(&absolute) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Failure::missing()),
            Err(_) => return Err(Failure::error("database path could not be inspected")),
        };
        if !metadata.is_file() {
            return Err(Failure::error("database path is not a regular file"));
        }
        let before = collect_footprint(&absolute, report)?;
        report.before = Some(before.clone());

        let canonical = fs::canonicalize(&absolute)
            .map_err(|_| Failure::error("database path identity is unavailable"))?;
        probe_existing_writer_lock(&canonical)?;
        let target_parent = canonical
            .parent()
            .ok_or_else(|| Failure::error("database path has no parent directory"))?;

        if dry_run {
            let temp_root = std::env::temp_dir();
            let required = required_dry_run_space(&before)?;
            report.free_space.required_bytes = Some(required);
            let available = available_space(&temp_root)?;
            report.free_space.available_bytes = Some(available);
            if available < required {
                report.free_space.sufficient = Some(false);
                report.free_space.reason = Some(
                    "insufficient free space in the temporary staging filesystem for a dry-run snapshot and candidate"
                        .into(),
                );
                return Err(Failure::error(
                    "insufficient free space in the temporary staging filesystem for a dry-run snapshot and candidate",
                ));
            }
            report.free_space.sufficient = Some(true);
            report.free_space.reason = None;

            let work = PrivateDir::create_in(&temp_root, DRY_RUN_PREFIX)?;
            let snapshot_db = work.path().join("snapshot.sqlite");
            let _ = take_consistent_snapshot(&absolute, &snapshot_db)?;
            maybe_fault(FaultPoint::AfterSnapshotCopy, None)?;
            let snapshot_digest = inspect_snapshot(&snapshot_db, report)?;
            let candidate = work.path().join("candidate.sqlite");
            let snapshot_connection = Connection::open_with_flags(
                &snapshot_db,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(|_| Failure::error("staged snapshot could not be opened"))?;
            if let Some(decision) = budget
                && skip_compaction(&snapshot_connection, &before, report, decision)?
            {
                return Ok(());
            }
            #[cfg(test)]
            test_faults::observe_snapshot(staging_directory_bytes(work.path(), 0));
            build_candidate_from(&snapshot_connection, &candidate)?;
            drop(snapshot_connection);
            let candidate_pages = verify_candidate(&candidate, &snapshot_digest, report)?;
            maybe_fault(FaultPoint::AfterCandidateVerified, None)?;
            let candidate_bytes = fs::symlink_metadata(&candidate)
                .map_err(|_| Failure::error("compacted candidate could not be measured"))?
                .len();
            let projected = project_after(&before, candidate_bytes)?;
            report.after = Some(projected.clone());
            report.after_projected = true;
            report.projection_note = Some(DRY_RUN_PROJECTION_NOTE);
            report.reclaimed_bytes = Some(before.total_bytes.saturating_sub(projected.total_bytes));
            report.pages_after = Some(candidate_pages);
            report.integrity_verified = Some(true);
            report.logical_equivalence_verified = Some(true);
            report.owner_only_permissions = Some(true);
            return Ok(());
        }

        let identity = DatabaseIdentity::capture(&canonical)?;
        let required = required_candidate_space(&before)?;
        report.free_space.required_bytes = Some(required);
        let available = available_space(target_parent)?;
        report.free_space.available_bytes = Some(available);
        let reclaimable = reclaimable_stale_staging_bytes(target_parent, &identity);
        if available.saturating_add(reclaimable) < required {
            report.free_space.sufficient = Some(false);
            report.free_space.reason = Some(
                "insufficient free space for compacted candidate staging after accounting for this database's stale staging"
                    .into(),
            );
            return Err(Failure::error(
                "insufficient free space for compacted candidate staging after accounting for this database's stale staging",
            ));
        }

        let lease = WriterLease::acquire(&absolute).map_err(map_lease_error)?;
        lease
            .verify_admission()
            .map_err(|_| Failure::error("writer lease became invalid before compaction"))?;
        let destination = open_exclusive_destination(&lease, report)?;
        let identity_under_lock = DatabaseIdentity::capture(&canonical)?;
        let under_lock = collect_footprint(&absolute, report)?;
        report.before = Some(under_lock.clone());
        if let Some(decision) = budget
            && skip_compaction(&destination, &under_lock, report, decision)?
        {
            return Ok(());
        }
        cleanup_stale_staging(target_parent, &identity_under_lock);
        let required = required_candidate_space(&under_lock)?;
        report.free_space.required_bytes = Some(required);
        let available = available_space(target_parent)?;
        report.free_space.available_bytes = Some(available);
        if available < required {
            report.free_space.sufficient = Some(false);
            report.free_space.reason =
                Some("insufficient free space for compacted candidate staging".into());
            return Err(Failure::error(
                "insufficient free space for compacted candidate staging",
            ));
        }
        report.free_space.sufficient = Some(true);
        report.free_space.reason = None;

        let staging = StagingDir::create_for_database(target_parent, &identity_under_lock)?;
        let source_digest = inspect_live_destination(&destination, report)?;
        maybe_fault(FaultPoint::AfterSnapshotCopy, None)?;

        let candidate = staging.path().join("candidate.sqlite");
        build_candidate_from(&destination, &candidate)?;
        let _candidate_pages = verify_candidate(&candidate, &source_digest, report)?;
        maybe_fault(FaultPoint::AfterCandidateVerified, None)?;
        lease
            .verify_admission()
            .map_err(|_| Failure::error("writer lease became invalid before cutover"))?;
        maybe_fault(FaultPoint::BeforeCutover, None)?;

        let after_pages = cutover_candidate(&candidate, destination, &source_digest, &canonical)?;
        maybe_fault(FaultPoint::AfterCutover, None)?;
        lease
            .verify_admission()
            .map_err(|_| Failure::error("writer lease became invalid after cutover"))?;

        let after = collect_footprint(&absolute, report)?;
        let reclaimed = report
            .before
            .as_ref()
            .map(|before| before.total_bytes.saturating_sub(after.total_bytes));
        report.after = Some(after);
        report.reclaimed_bytes = reclaimed;
        report.pages_after = Some(after_pages);
        report.integrity_verified = Some(true);
        report.logical_equivalence_verified = Some(true);
        report.owner_only_permissions = Some(true);
        report.active_exclusion_verified = Some(true);
        Ok(())
    }

    fn maybe_fault(point: FaultPoint, candidate: Option<&Path>) -> Result<(), Failure> {
        test_faults::maybe_fault(point, candidate).map_err(Failure::error)
    }

    fn available_space(path: &Path) -> Result<u64, Failure> {
        #[cfg(test)]
        if let Some(bytes) = test_faults::space_override() {
            return Ok(bytes);
        }
        let stat = rustix::fs::statvfs(path).map_err(|_| {
            Failure::error("free space on the database filesystem could not be measured")
        })?;
        stat.f_bavail
            .checked_mul(stat.f_frsize)
            .ok_or_else(|| Failure::error("available free space exceeds the supported range"))
    }

    const SPACE_SAFETY_MIN_BYTES: u64 = 1024 * 1024;

    fn space_safety_margin(source_bytes: u64) -> u64 {
        source_bytes
            .checked_div(8)
            .unwrap_or(0)
            .max(SPACE_SAFETY_MIN_BYTES)
    }

    fn required_candidate_space(footprint: &CompactionFootprint) -> Result<u64, Failure> {
        let source = footprint
            .main_bytes
            .checked_add(footprint.wal_bytes)
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))?;
        let triple = source
            .checked_mul(3)
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))?;
        let sidecar_margin = footprint
            .journal_bytes
            .checked_add(footprint.shm_bytes)
            .and_then(|value| value.checked_add(footprint.other_sidecar_bytes))
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))?;
        triple
            .checked_add(sidecar_margin)
            .and_then(|value| value.checked_add(space_safety_margin(source)))
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))
    }

    fn required_dry_run_space(footprint: &CompactionFootprint) -> Result<u64, Failure> {
        let source = footprint
            .main_bytes
            .checked_add(footprint.wal_bytes)
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))?;
        let snapshot = source
            .checked_add(footprint.journal_bytes)
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))?;
        // Keep the snapshot copy plus the full worst-case actual peak bound
        // (candidate, VACUUM temporary storage, WAL-heavy cutover/checkpoint
        // growth, sidecars and margin) so dry-run never understates a
        // WAL-heavy source.
        let actual_peak = required_candidate_space(footprint)?;
        snapshot
            .checked_add(actual_peak)
            .ok_or_else(|| Failure::error("required free space exceeds the supported range"))
    }

    #[cfg(test)]
    pub(super) fn test_required_candidate_space(footprint: &CompactionFootprint) -> u64 {
        required_candidate_space(footprint).expect("required candidate space")
    }

    #[cfg(test)]
    pub(super) fn test_required_dry_run_space(footprint: &CompactionFootprint) -> u64 {
        required_dry_run_space(footprint).expect("required dry-run space")
    }

    fn project_after(
        before: &CompactionFootprint,
        candidate_bytes: u64,
    ) -> Result<CompactionFootprint, Failure> {
        // Dry-run cannot know which pre-existing sidecars SQLite will retain
        // or delete during cutover. Keep them in the projected footprint so
        // the projection never overstates reclamation.
        let retained_sidecars = before
            .wal_bytes
            .checked_add(before.shm_bytes)
            .and_then(|value| value.checked_add(before.journal_bytes))
            .and_then(|value| value.checked_add(before.other_sidecar_bytes))
            .ok_or_else(|| Failure::error("projected footprint exceeds the supported range"))?;
        let total = candidate_bytes
            .checked_add(retained_sidecars)
            .ok_or_else(|| Failure::error("projected footprint exceeds the supported range"))?;
        Ok(CompactionFootprint {
            main_bytes: candidate_bytes,
            wal_bytes: before.wal_bytes,
            shm_bytes: before.shm_bytes,
            journal_bytes: before.journal_bytes,
            other_sidecar_bytes: before.other_sidecar_bytes,
            total_bytes: total,
        })
    }

    fn current_euid() -> Option<u32> {
        #[cfg(target_os = "linux")]
        {
            let mut file = fs::File::open("/proc/self/status").ok()?;
            let mut buffer = [0u8; 8192];
            let mut filled = 0usize;
            loop {
                let read = file.read(&mut buffer[filled..]).ok()?;
                if read == 0 || filled == buffer.len() {
                    break;
                }
                filled += read;
            }
            let text = std::str::from_utf8(&buffer[..filled]).ok()?;
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("Uid:") {
                    let mut parts = rest.split_whitespace();
                    let _real = parts.next()?;
                    let effective = parts.next()?;
                    return effective.parse().ok();
                }
            }
            None
        }
        #[cfg(target_os = "macos")]
        {
            for _ in 0..16 {
                let sequence = PRIVATE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    ".agenturm-compaction-euid-{}-{sequence}",
                    std::process::id()
                ));
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {
                        let uid = fs::symlink_metadata(&path).ok().map(|meta| meta.uid());
                        let _ = fs::remove_dir_all(&path);
                        return uid;
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(_) => return None,
                }
            }
            None
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            None
        }
    }

    fn current_euid_or_failure() -> Result<u32, Failure> {
        current_euid().ok_or_else(|| Failure::error("current process ownership is unavailable"))
    }

    fn is_private_owner(metadata: &Metadata, euid: u32) -> bool {
        metadata.is_file()
            && metadata.uid() == euid
            && metadata.permissions().mode() & 0o7777 == 0o600
    }

    fn is_owner_only(metadata: &Metadata, euid: u32) -> bool {
        metadata.is_file() && metadata.uid() == euid && metadata.permissions().mode() & 0o077 == 0
    }

    fn optional_metadata(path: &Path) -> Result<Option<Metadata>, Failure> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    return Err(Failure::error("known sidecar is not a regular file"));
                }
                Ok(Some(metadata))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Failure::error("known sidecar could not be inspected")),
        }
    }

    fn collect_footprint(
        path: &Path,
        report: &mut CompactionReport,
    ) -> Result<CompactionFootprint, Failure> {
        let euid = current_euid_or_failure()?;
        let main = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Failure::missing()),
            Err(_) => return Err(Failure::error("database path could not be inspected")),
        };
        if !main.is_file() {
            return Err(Failure::error("database path is not a regular file"));
        }
        if !is_private_owner(&main, euid) {
            report.owner_only_permissions = Some(false);
            return Err(Failure::error(
                "database or sidecar permissions are not owner-only (0600)",
            ));
        }
        if main.nlink() != 1 {
            return Err(Failure::error("database file has multiple hard links"));
        }
        let wal = optional_metadata(&suffixed(path, "-wal"))?;
        let shm = optional_metadata(&suffixed(path, "-shm"))?;
        let journal = optional_metadata(&suffixed(path, "-journal"))?;
        let mut other_sidecar_bytes = 0u64;
        let mut permissions_ok = true;
        for (_, suffix) in OTHER_SIDECARS {
            if let Some(metadata) = optional_metadata(&suffixed(path, suffix))? {
                if !is_owner_only(&metadata, euid) {
                    permissions_ok = false;
                }
                other_sidecar_bytes =
                    other_sidecar_bytes
                        .checked_add(metadata.len())
                        .ok_or_else(|| {
                            Failure::error("database footprint exceeds the supported range")
                        })?;
            }
        }
        for metadata in [&wal, &shm, &journal].into_iter().flatten() {
            if !is_owner_only(metadata, euid) {
                permissions_ok = false;
            }
        }
        if !permissions_ok {
            report.owner_only_permissions = Some(false);
            return Err(Failure::error(
                "database or sidecar permissions are not owner-only (0600)",
            ));
        }
        let main_bytes = main.len();
        let wal_bytes = wal.as_ref().map_or(0, Metadata::len);
        let shm_bytes = shm.as_ref().map_or(0, Metadata::len);
        let journal_bytes = journal.as_ref().map_or(0, Metadata::len);
        let total_bytes = main_bytes
            .checked_add(wal_bytes)
            .and_then(|value| value.checked_add(shm_bytes))
            .and_then(|value| value.checked_add(journal_bytes))
            .and_then(|value| value.checked_add(other_sidecar_bytes))
            .ok_or_else(|| Failure::error("database footprint exceeds the supported range"))?;
        report.owner_only_permissions = Some(true);
        Ok(CompactionFootprint {
            main_bytes,
            wal_bytes,
            shm_bytes,
            journal_bytes,
            other_sidecar_bytes,
            total_bytes,
        })
    }

    fn writer_lock_path(target: &Path) -> Option<PathBuf> {
        let parent = target.parent()?;
        let basename = target.file_name()?;
        let mut filename = OsString::from(".");
        filename.push(basename);
        filename.push(".agenturm-writer.lock");
        Some(parent.join(filename))
    }

    fn probe_existing_writer_lock(target: &Path) -> Result<(), Failure> {
        let Some(lock_path) = writer_lock_path(target) else {
            return Err(Failure::error("writer lease lock path is unavailable"));
        };
        let metadata = match fs::symlink_metadata(&lock_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => {
                return Err(Failure::error(
                    "writer lease lock path could not be inspected",
                ));
            }
        };
        let euid = current_euid_or_failure()?;
        if !metadata.is_file()
            || metadata.uid() != euid
            || metadata.permissions().mode() & 0o7777 != 0o600
        {
            return Err(Failure::error("writer lease lock permissions are unsafe"));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32
                    | rustix::fs::OFlags::NONBLOCK.bits() as i32,
            )
            .open(&lock_path)
            .map_err(|_| Failure::error("writer lease lock could not be inspected"))?;
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::ResourceBusy
                ) =>
            {
                Err(Failure::busy(
                    "active writer lease is held; compaction requires exclusive access",
                ))
            }
            Err(_) => Err(Failure::error("writer lease lock could not be inspected")),
        }
    }

    fn map_lease_error(error: io::Error) -> Failure {
        match error.kind() {
            ErrorKind::WouldBlock => {
                Failure::busy("active writer lease is held; compaction requires exclusive access")
            }
            ErrorKind::PermissionDenied => {
                Failure::error("writer lease identity or permissions are unsafe")
            }
            _ => Failure::error("writer lease is unavailable"),
        }
    }

    fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
        matches!(
            error.sqlite_error_code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        )
    }

    fn open_exclusive_destination(
        lease: &WriterLease,
        report: &mut CompactionReport,
    ) -> Result<Connection, Failure> {
        lease
            .verify_admission()
            .map_err(|_| Failure::error("writer lease became invalid before opening database"))?;
        let connection = Connection::open_with_flags(
            lease.database_path(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|error| {
            if is_sqlite_busy(&error) {
                Failure::busy("database is busy; active reader or writer could not be excluded")
            } else {
                Failure::error("database could not be opened exclusively")
            }
        })?;
        connection
            .busy_timeout(Duration::from_millis(0))
            .map_err(|_| Failure::error("database busy timeout could not be configured"))?;
        lease
            .verify_admission()
            .map_err(|_| Failure::error("writer lease became invalid while opening database"))?;
        let mode: String = connection
            .query_row("PRAGMA locking_mode = EXCLUSIVE", [], |row| row.get(0))
            .map_err(|error| {
                if is_sqlite_busy(&error) {
                    Failure::busy("database is busy; active reader or writer could not be excluded")
                } else {
                    Failure::error("database locking mode could not be configured")
                }
            })?;
        if !mode.eq_ignore_ascii_case("exclusive") {
            return Err(Failure::error("database locking mode is unavailable"));
        }
        match connection.execute_batch("BEGIN EXCLUSIVE") {
            Ok(()) => {}
            Err(error) if is_sqlite_busy(&error) => {
                report.active_exclusion_verified = Some(false);
                return Err(Failure::busy(
                    "database is busy; active reader or writer could not be excluded",
                ));
            }
            Err(_) => {
                report.active_exclusion_verified = Some(false);
                return Err(Failure::error("database could not be opened exclusively"));
            }
        }
        if let Err(error) = connection.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        }) {
            let _ = connection.execute_batch("ROLLBACK");
            report.active_exclusion_verified = Some(false);
            if is_sqlite_busy(&error) {
                return Err(Failure::busy(
                    "database is busy; active reader or writer could not be excluded",
                ));
            }
            return Err(Failure::error(
                "database could not be read exclusively; source may be corrupted",
            ));
        }
        connection.execute_batch("COMMIT").map_err(|_| {
            Failure::error("database exclusive lock could not be released to writer mode")
        })?;
        report.active_exclusion_verified = Some(true);
        Ok(connection)
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct DatabaseIdentity {
        hash: String,
    }

    impl DatabaseIdentity {
        fn capture(target: &Path) -> Result<Self, Failure> {
            let metadata = match fs::symlink_metadata(target) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => return Err(Failure::missing()),
                Err(_) => return Err(Failure::error("database identity could not be inspected")),
            };
            if !metadata.is_file() {
                return Err(Failure::error(
                    "database identity target is not a regular file",
                ));
            }
            let mut hash = Sha256::new();
            hash.update(b"agenturm-storage-v2-compaction-staging/1\0");
            hash.update(target.as_os_str().as_bytes());
            hash.update([0u8]);
            hash.update(metadata.dev().to_be_bytes());
            hash.update(metadata.ino().to_be_bytes());
            Ok(Self {
                hash: format!("{:x}", hash.finalize()),
            })
        }

        fn staging_prefix(&self) -> String {
            format!("{STAGING_NAME_PREFIX}{}-", self.hash)
        }

        fn marker_contents(&self) -> String {
            format!("agenturm-compact-staging/1\n{}\n", self.hash)
        }
    }

    struct StagingDir {
        path: PathBuf,
    }

    impl StagingDir {
        fn create_for_database(
            parent: &Path,
            identity: &DatabaseIdentity,
        ) -> Result<Self, Failure> {
            let prefix = identity.staging_prefix();
            let marker_contents = identity.marker_contents();
            let euid = current_euid_or_failure()?;
            for _ in 0..64 {
                let sequence = PRIVATE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos());
                let path =
                    parent.join(format!("{prefix}{}-{stamp}-{sequence}", std::process::id()));
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {
                        let prepared = (|| -> Result<(), Failure> {
                            let metadata = fs::symlink_metadata(&path).map_err(|_| {
                                Failure::error(
                                    "private compaction staging directory is unavailable",
                                )
                            })?;
                            if !metadata.is_dir()
                                || !metadata.file_type().is_dir()
                                || metadata.uid() != euid
                                || metadata.permissions().mode() & 0o777 != 0o700
                            {
                                return Err(Failure::error(
                                    "private compaction staging directory permissions are unsafe",
                                ));
                            }
                            let marker_path = path.join(STAGING_MARKER);
                            let mut options = OpenOptions::new();
                            options
                                .write(true)
                                .create_new(true)
                                .mode(0o600)
                                .custom_flags(
                                    rustix::fs::OFlags::NOFOLLOW.bits() as i32
                                        | rustix::fs::OFlags::CLOEXEC.bits() as i32,
                                );
                            let mut marker = options.open(&marker_path).map_err(|_| {
                                Failure::error(
                                    "private compaction staging marker could not be created",
                                )
                            })?;
                            marker.write_all(marker_contents.as_bytes()).map_err(|_| {
                                Failure::error(
                                    "private compaction staging marker could not be written",
                                )
                            })?;
                            marker.sync_all().map_err(|_| {
                                Failure::error(
                                    "private compaction staging marker could not be synced",
                                )
                            })?;
                            drop(marker);
                            let marker_metadata =
                                fs::symlink_metadata(&marker_path).map_err(|_| {
                                    Failure::error(
                                        "private compaction staging marker could not be verified",
                                    )
                                })?;
                            if !marker_metadata.is_file()
                                || marker_metadata.uid() != euid
                                || marker_metadata.permissions().mode() & 0o7777 != 0o600
                                || marker_metadata.nlink() != 1
                            {
                                return Err(Failure::error(
                                    "private compaction staging marker permissions are unsafe",
                                ));
                            }
                            Ok(())
                        })();
                        match prepared {
                            Ok(()) => return Ok(Self { path }),
                            Err(error) => {
                                let _ = fs::remove_dir_all(&path);
                                return Err(error);
                            }
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(_) => {
                        return Err(Failure::error(
                            "private compaction staging directory is unavailable",
                        ));
                    }
                }
            }
            Err(Failure::error(
                "private compaction staging directory is unavailable",
            ))
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for StagingDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(test)]
    pub(super) fn test_create_stale_staging(
        database_path: &Path,
        parent: &Path,
        payload: &[u8],
    ) -> PathBuf {
        let canonical = fs::canonicalize(database_path).expect("canonical database path");
        let identity = DatabaseIdentity::capture(&canonical).expect("database identity");
        let staging =
            StagingDir::create_for_database(parent, &identity).expect("create test staging");
        let path = staging.path().to_path_buf();
        fs::write(path.join("leftover"), payload).expect("write staging payload");
        std::mem::forget(staging);
        path
    }

    struct PrivateDir {
        path: PathBuf,
    }

    impl PrivateDir {
        fn create_in(parent: &Path, prefix: &str) -> Result<Self, Failure> {
            for _ in 0..64 {
                let sequence = PRIVATE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos());
                let path =
                    parent.join(format!("{prefix}{}-{stamp}-{sequence}", std::process::id()));
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                match builder.create(&path) {
                    Ok(()) => {
                        let metadata = fs::symlink_metadata(&path).map_err(|_| {
                            Failure::error("private compaction staging directory is unavailable")
                        })?;
                        let euid = current_euid_or_failure()?;
                        if !metadata.is_dir()
                            || metadata.uid() != euid
                            || metadata.permissions().mode() & 0o777 != 0o700
                        {
                            let _ = fs::remove_dir_all(&path);
                            return Err(Failure::error(
                                "private compaction staging directory permissions are unsafe",
                            ));
                        }
                        return Ok(Self { path });
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                    Err(_) => {
                        return Err(Failure::error(
                            "private compaction staging directory is unavailable",
                        ));
                    }
                }
            }
            Err(Failure::error(
                "private compaction staging directory is unavailable",
            ))
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for PrivateDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn valid_stale_staging_marker(path: &Path, identity: &DatabaseIdentity, euid: u32) -> bool {
        let marker_path = path.join(STAGING_MARKER);
        let metadata = match fs::symlink_metadata(&marker_path) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if !metadata.is_file()
            || metadata.uid() != euid
            || metadata.permissions().mode() & 0o7777 != 0o600
            || metadata.nlink() != 1
        {
            return false;
        }
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32,
            )
            .open(&marker_path)
        {
            Ok(file) => file,
            Err(_) => return false,
        };
        let opened = match file.metadata() {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if !opened.is_file()
            || opened.uid() != euid
            || opened.permissions().mode() & 0o7777 != 0o600
            || opened.nlink() != 1
        {
            return false;
        }
        let mut buffer = [0u8; 256];
        let mut filled = 0usize;
        loop {
            if filled == buffer.len() {
                return false;
            }
            match file.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(_) => return false,
            }
        }
        let expected = identity.marker_contents();
        buffer[..filled] == expected.as_bytes()[..]
    }

    fn validate_stale_staging_dir(path: &Path, identity: &DatabaseIdentity, euid: u32) -> bool {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        metadata.is_dir()
            && metadata.file_type().is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == euid
            && metadata.permissions().mode() & 0o777 == 0o700
            && valid_stale_staging_marker(path, identity, euid)
    }

    fn staging_directory_bytes(path: &Path, depth: usize) -> u64 {
        if depth > 4 {
            return 0;
        }
        let Ok(entries) = fs::read_dir(path) else {
            return 0;
        };
        let mut total = 0u64;
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            } else if metadata.is_dir() && !metadata.file_type().is_symlink() {
                total = total.saturating_add(staging_directory_bytes(&entry_path, depth + 1));
            }
        }
        total
    }

    fn reclaimable_stale_staging_bytes(parent: &Path, identity: &DatabaseIdentity) -> u64 {
        let Ok(euid) = current_euid_or_failure() else {
            return 0;
        };
        let prefix = identity.staging_prefix();
        let Ok(entries) = fs::read_dir(parent) else {
            return 0;
        };
        let mut total = 0u64;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&prefix) {
                continue;
            }
            let path = entry.path();
            if validate_stale_staging_dir(&path, identity, euid) {
                total = total.saturating_add(staging_directory_bytes(&path, 0));
            }
        }
        total
    }

    fn cleanup_stale_staging(parent: &Path, identity: &DatabaseIdentity) {
        let Ok(euid) = current_euid_or_failure() else {
            return;
        };
        let prefix = identity.staging_prefix();
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&prefix) {
                continue;
            }
            let path = entry.path();
            if validate_stale_staging_dir(&path, identity, euid) {
                let _ = fs::remove_dir_all(path);
            }
        }
    }

    fn suffixed(path: &Path, suffix: &str) -> PathBuf {
        let mut raw: OsString = path.as_os_str().to_os_string();
        raw.push(suffix);
        PathBuf::from(raw)
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct FileIdentity {
        dev: u64,
        ino: u64,
        size: u64,
        mtime: i64,
        mtime_nsec: i64,
    }

    impl FileIdentity {
        fn from_metadata(metadata: &Metadata) -> Self {
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
                size: metadata.len(),
                mtime: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct SourceIdentities {
        main: FileIdentity,
        wal: Option<FileIdentity>,
        journal: Option<FileIdentity>,
    }

    fn capture_source_identities(source: &Path) -> Result<SourceIdentities, Failure> {
        let main = match fs::symlink_metadata(source) {
            Ok(metadata) if metadata.is_file() => FileIdentity::from_metadata(&metadata),
            Ok(_) => {
                return Err(Failure::error(
                    "database snapshot source is not a regular file",
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(Failure::missing()),
            Err(_) => return Err(Failure::error("database snapshot source is unavailable")),
        };
        let optional = |suffix: &str| -> Result<Option<FileIdentity>, Failure> {
            match fs::symlink_metadata(suffixed(source, suffix)) {
                Ok(metadata) if metadata.is_file() => {
                    Ok(Some(FileIdentity::from_metadata(&metadata)))
                }
                Ok(_) => Err(Failure::error(
                    "database snapshot source sidecar is not a regular file",
                )),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(_) => Err(Failure::error(
                    "database snapshot source sidecar is unavailable",
                )),
            }
        };
        Ok(SourceIdentities {
            main,
            wal: optional("-wal")?,
            journal: optional("-journal")?,
        })
    }

    fn remove_snapshot_paths(destination: &Path) -> Result<(), Failure> {
        for suffix in ["", "-wal", "-journal"] {
            match fs::remove_file(suffixed(destination, suffix)) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err(Failure::error("snapshot staging file could not be reset")),
            }
        }
        Ok(())
    }

    fn copy_snapshot_file(
        source: &Path,
        destination: &Path,
        expected: FileIdentity,
    ) -> Result<bool, Failure> {
        let mut input = match OpenOptions::new()
            .read(true)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32,
            )
            .open(source)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(_) => {
                return Err(Failure::error(
                    "database snapshot source could not be opened",
                ));
            }
        };
        let before = input
            .metadata()
            .map_err(|_| Failure::error("database snapshot source could not be inspected"))?;
        if !before.is_file() || FileIdentity::from_metadata(&before) != expected {
            return Ok(false);
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32,
            )
            .open(destination)
            .map_err(|_| Failure::error("snapshot staging file could not be created"))?;
        let mut buffer = vec![0u8; SNAPSHOT_CHUNK_BYTES];
        loop {
            let read = input
                .read(&mut buffer)
                .map_err(|_| Failure::error("database snapshot copy failed"))?;
            if read == 0 {
                break;
            }
            output
                .write_all(&buffer[..read])
                .map_err(|_| Failure::error("database snapshot copy failed"))?;
        }
        output
            .flush()
            .map_err(|_| Failure::error("database snapshot copy failed"))?;
        let after = input
            .metadata()
            .map_err(|_| Failure::error("database snapshot source could not be inspected"))?;
        let source_metadata = match fs::symlink_metadata(source) {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => return Ok(false),
        };
        let before_identity = FileIdentity::from_metadata(&before);
        Ok(FileIdentity::from_metadata(&after) == before_identity
            && FileIdentity::from_metadata(&source_metadata) == before_identity)
    }

    fn copy_snapshot_set_once(
        source: &Path,
        destination: &Path,
    ) -> Result<Option<SourceIdentities>, Failure> {
        let identities = capture_source_identities(source)?;
        if !copy_snapshot_file(source, destination, identities.main)? {
            return Ok(None);
        }
        for (suffix, expected) in [("-wal", identities.wal), ("-journal", identities.journal)] {
            if let Some(identity) = expected
                && !copy_snapshot_file(
                    &suffixed(source, suffix),
                    &suffixed(destination, suffix),
                    identity,
                )?
            {
                return Ok(None);
            }
        }
        let after = capture_source_identities(source)?;
        if after != identities {
            return Ok(None);
        }
        Ok(Some(after))
    }

    fn take_consistent_snapshot(
        source: &Path,
        destination: &Path,
    ) -> Result<SourceIdentities, Failure> {
        for _ in 0..SNAPSHOT_ATTEMPTS {
            remove_snapshot_paths(destination)?;
            if let Some(identities) = copy_snapshot_set_once(source, destination)? {
                return Ok(identities);
            }
        }
        Err(Failure::busy(
            "database changed while taking a consistent snapshot; retry compaction",
        ))
    }

    fn read_pages(connection: &Connection) -> Result<CompactionPageStatus, Failure> {
        let page_size: i64 = connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(|_| Failure::error("database page measurements are unavailable"))?;
        let page_count: i64 = connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(|_| Failure::error("database page measurements are unavailable"))?;
        let free_pages: i64 = connection
            .pragma_query_value(None, "freelist_count", |row| row.get(0))
            .map_err(|_| Failure::error("database page measurements are unavailable"))?;
        if page_size <= 0 || page_count < 0 || free_pages < 0 || free_pages > page_count {
            return Err(Failure::error("database page measurements are unavailable"));
        }
        let page_size = page_size as u64;
        let page_count = page_count as u64;
        let free_pages = free_pages as u64;
        Ok(CompactionPageStatus {
            page_size,
            page_count,
            free_pages,
            used_pages: page_count - free_pages,
        })
    }

    fn map_store_open_error(error: StoreError) -> Failure {
        match error {
            StoreError::UnsupportedSchema(_) => {
                Failure::error("database schema version is not supported")
            }
            StoreError::UnrecognizedDatabase => {
                Failure::error("database is not a recognized Agenturm store")
            }
            _ => Failure::error("database could not be read in read-only mode"),
        }
    }

    fn inspect_snapshot(
        snapshot_db: &Path,
        report: &mut CompactionReport,
    ) -> Result<LogicalDigest, Failure> {
        Store::open_read_only(snapshot_db).map_err(map_store_open_error)?;
        let connection = Connection::open_with_flags(
            snapshot_db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Failure::error("database could not be opened for integrity verification"))?;
        let integrity = verify_database_integrity(&connection)
            .map_err(|_| Failure::error("database integrity verification failed"))?;
        if !integrity {
            return Err(Failure::error("database integrity check failed"));
        }
        report.pages_before = Some(read_pages(&connection)?);
        logical_digest(&connection)
            .map_err(|_| Failure::error("database logical contents could not be read"))
    }

    fn sync_file(path: &Path) -> Result<(), Failure> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32,
            )
            .open(path)
            .map_err(|_| Failure::error("compaction staging file could not be opened for sync"))?;
        file.sync_all()
            .map_err(|_| Failure::error("compaction staging file could not be synced"))
    }

    fn validate_history(connection: &Connection) -> Result<(), Failure> {
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|_| Failure::error("database schema version could not be read"))?;
        if !(8..=crate::SCHEMA_VERSION).contains(&version) {
            return Err(Failure::error("database schema version is not supported"));
        }
        crate::validate_marked_shape(connection, version).map_err(|error| match error {
            StoreError::UnsupportedSchema(_) => {
                Failure::error("database schema version is not supported")
            }
            StoreError::UnrecognizedDatabase => {
                Failure::error("database is not a recognized Agenturm store")
            }
            _ => Failure::error("database is not a recognized Agenturm store"),
        })
    }

    fn inspect_live_destination(
        connection: &Connection,
        report: &mut CompactionReport,
    ) -> Result<LogicalDigest, Failure> {
        validate_history(connection)?;
        let integrity = verify_database_integrity(connection)
            .map_err(|_| Failure::error("database integrity verification failed"))?;
        if !integrity {
            return Err(Failure::error("database integrity check failed"));
        }
        report.pages_before = Some(read_pages(connection)?);
        logical_digest(connection)
            .map_err(|_| Failure::error("database logical contents could not be read"))
    }

    fn build_candidate_from(source: &Connection, candidate_path: &Path) -> Result<(), Failure> {
        let candidate_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(
                rustix::fs::OFlags::NOFOLLOW.bits() as i32
                    | rustix::fs::OFlags::CLOEXEC.bits() as i32,
            )
            .open(candidate_path)
            .map_err(|_| Failure::error("compacted candidate could not be created"))?;
        drop(candidate_file);
        let mut candidate = Connection::open_with_flags(
            candidate_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Failure::error("compacted candidate could not be opened"))?;
        candidate
            .busy_timeout(Duration::from_millis(0))
            .map_err(|_| Failure::error("compacted candidate busy timeout failed"))?;
        {
            let backup = Backup::new(source, &mut candidate)
                .map_err(|_| Failure::error("compacted candidate backup could not start"))?;
            loop {
                match backup.step(PAGES_PER_STEP).map_err(|error| {
                    if is_sqlite_busy(&error) {
                        Failure::busy("compacted candidate backup remained busy")
                    } else {
                        Failure::error("compacted candidate backup failed")
                    }
                })? {
                    StepResult::Done => break,
                    StepResult::More => {
                        maybe_fault(FaultPoint::DuringCandidateBackup, Some(candidate_path))?;
                    }
                    StepResult::Busy | StepResult::Locked => {
                        return Err(Failure::busy("compacted candidate backup remained busy"));
                    }
                    _ => return Err(Failure::error("compacted candidate backup failed")),
                }
            }
        }
        #[cfg(test)]
        test_faults::observe_candidate_full(
            fs::symlink_metadata(candidate_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        );
        let journal_mode: String = candidate
            .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
            .map_err(|_| Failure::error("compacted candidate journal mode could not be reset"))?;
        if !journal_mode.eq_ignore_ascii_case("delete") {
            return Err(Failure::error(
                "compacted candidate journal mode could not be reset",
            ));
        }
        candidate
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 PRAGMA secure_delete = ON;
                 PRAGMA trusted_schema = OFF;
                 VACUUM;",
            )
            .map_err(|_| Failure::error("compacted candidate VACUUM failed"))?;
        candidate
            .close()
            .map_err(|_| Failure::error("compacted candidate could not be closed"))?;
        for suffix in ["-wal", "-shm", "-journal"] {
            if fs::symlink_metadata(suffixed(candidate_path, suffix)).is_ok() {
                return Err(Failure::error("compacted candidate left SQLite sidecars"));
            }
        }
        sync_file(candidate_path)?;
        #[cfg(test)]
        test_faults::observe_candidate_final(
            fs::symlink_metadata(candidate_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        );
        maybe_fault(FaultPoint::AfterCandidateBuilt, Some(candidate_path))?;
        Ok(())
    }

    fn verify_candidate(
        candidate_path: &Path,
        expected: &LogicalDigest,
        report: &mut CompactionReport,
    ) -> Result<CompactionPageStatus, Failure> {
        let metadata = fs::symlink_metadata(candidate_path)
            .map_err(|_| Failure::error("compacted candidate could not be inspected"))?;
        let euid = current_euid_or_failure()?;
        if !is_private_owner(&metadata, euid) || metadata.nlink() != 1 {
            report.owner_only_permissions = Some(false);
            return Err(Failure::error(
                "compacted candidate permissions are not owner-only (0600)",
            ));
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            if fs::symlink_metadata(suffixed(candidate_path, suffix)).is_ok() {
                return Err(Failure::error("compacted candidate left SQLite sidecars"));
            }
        }
        if let Err(error) = Store::open_read_only(candidate_path) {
            return Err(match error {
                StoreError::UnsupportedSchema(_) | StoreError::UnrecognizedDatabase => {
                    Failure::error("compacted candidate is not a recognized Agenturm store")
                }
                _ => Failure::error("compacted candidate failed integrity verification"),
            });
        }
        let connection = Connection::open_with_flags(
            candidate_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Failure::error("compacted candidate failed integrity verification"))?;
        let integrity = verify_database_integrity(&connection)
            .map_err(|_| Failure::error("compacted candidate failed integrity verification"))?;
        if !integrity {
            return Err(Failure::error(
                "compacted candidate failed integrity verification",
            ));
        }
        let pages = read_pages(&connection)
            .map_err(|_| Failure::error("compacted candidate page measurements failed"))?;
        let digest = logical_digest(&connection)
            .map_err(|_| Failure::error("compacted candidate logical contents failed"))?;
        if digest != *expected {
            report.logical_equivalence_verified = Some(false);
            return Err(Failure::error("logical equivalence verification failed"));
        }
        report.logical_equivalence_verified = Some(true);
        Ok(pages)
    }

    fn cutover_candidate(
        candidate_path: &Path,
        mut destination: Connection,
        expected: &LogicalDigest,
        database_path: &Path,
    ) -> Result<CompactionPageStatus, Failure> {
        #[cfg(not(test))]
        let _ = database_path;
        let candidate = Connection::open_with_flags(
            candidate_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| Failure::error("compacted candidate could not be opened for cutover"))?;
        {
            let backup = Backup::new(&candidate, &mut destination)
                .map_err(|_| Failure::error("cutover backup could not start"))?;
            loop {
                match backup.step(PAGES_PER_STEP).map_err(|error| {
                    if is_sqlite_busy(&error) {
                        Failure::busy("database became busy during cutover")
                    } else {
                        Failure::error("cutover backup failed")
                    }
                })? {
                    StepResult::Done => break,
                    StepResult::More => maybe_fault(FaultPoint::DuringCutover, None)?,
                    StepResult::Busy | StepResult::Locked => {
                        return Err(Failure::busy("database became busy during cutover"));
                    }
                    _ => return Err(Failure::error("cutover backup failed")),
                }
            }
        }
        drop(candidate);
        #[cfg(test)]
        {
            let candidate_bytes = fs::symlink_metadata(candidate_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            let wal_bytes = fs::symlink_metadata(suffixed(database_path, "-wal"))
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            test_faults::observe_cutover_before(candidate_bytes, wal_bytes);
        }
        maybe_fault(FaultPoint::AfterCutoverCommit, None)?;
        let journal_mode: String = destination
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .map_err(|_| Failure::error("database journal mode could not be read after cutover"))?;
        if journal_mode.eq_ignore_ascii_case("wal") {
            let busy: i64 = destination
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
                .map_err(|_| Failure::error("WAL checkpoint failed after cutover"))?;
            if busy != 0 {
                return Err(Failure::error(
                    "WAL checkpoint did not complete after cutover",
                ));
            }
        }
        #[cfg(test)]
        test_faults::observe_cutover_after(
            fs::symlink_metadata(database_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        );
        let integrity = verify_database_integrity(&destination)
            .map_err(|_| Failure::error("compacted history integrity verification failed"))?;
        if !integrity {
            return Err(Failure::error(
                "compacted history failed integrity verification",
            ));
        }
        let pages = read_pages(&destination)
            .map_err(|_| Failure::error("compacted history page measurements failed"))?;
        let digest = logical_digest(&destination)
            .map_err(|_| Failure::error("compacted history logical contents failed"))?;
        if digest != *expected {
            return Err(Failure::error(
                "post-cutover logical equivalence verification failed",
            ));
        }
        destination
            .close()
            .map_err(|_| Failure::error("database connection could not be closed after cutover"))?;
        Ok(pages)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TableDigest {
    rows: u64,
    digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LogicalDigest {
    user_version: i64,
    application_id: i64,
    encoding: String,
    schema: String,
    tables: BTreeMap<String, TableDigest>,
}

fn hash_value(hash: &mut Sha256, value: ValueRef<'_>) {
    match value {
        ValueRef::Null => hash.update([0u8]),
        ValueRef::Integer(value) => {
            hash.update([1u8]);
            hash.update(value.to_be_bytes());
        }
        ValueRef::Real(value) => {
            hash.update([2u8]);
            hash.update(value.to_bits().to_be_bytes());
        }
        ValueRef::Text(value) => {
            hash.update([3u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
        ValueRef::Blob(value) => {
            hash.update([4u8]);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
    }
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn logical_digest(connection: &Connection) -> rusqlite::Result<LogicalDigest> {
    let user_version: i64 =
        connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application_id: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let encoding: String = connection.pragma_query_value(None, "encoding", |row| row.get(0))?;
    let schema = {
        let mut hash = Sha256::new();
        let mut statement = connection.prepare(
            "SELECT type, name, tbl_name, COALESCE(sql, '')
             FROM sqlite_schema
             ORDER BY type, name, tbl_name, COALESCE(sql, '')",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            for index in 0..4 {
                hash_value(&mut hash, row.get_ref(index)?);
            }
        }
        format!("{:x}", hash.finalize())
    };
    let mut tables = BTreeMap::new();
    let names = {
        let mut statement = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")?;
        let mapped = statement.query_map([], |row| row.get::<_, String>(0))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let rowid_tables = {
        let mut statement = connection.prepare(
            "SELECT name, wr FROM pragma_table_list WHERE schema = 'main' AND type = 'table'",
        )?;
        let mapped = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut rowid_tables = BTreeMap::new();
        for row in mapped {
            let (name, without_rowid) = row?;
            rowid_tables.insert(name, without_rowid == 0);
        }
        rowid_tables
    };
    for name in names {
        let column_count = {
            let mut statement =
                connection.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
            let mapped = statement.query_map([&name], |row| row.get::<_, String>(0))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?.len()
        };
        let has_rowid = rowid_tables.get(&name).copied().unwrap_or(false);
        let sql = if has_rowid {
            let order = if column_count == 0 {
                "1".to_owned()
            } else {
                (2..=column_count + 1)
                    .map(|index| index.to_string())
                    .chain(std::iter::once("1".to_owned()))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!(
                "SELECT rowid, * FROM {} ORDER BY {order}",
                quote_identifier(&name)
            )
        } else {
            let order = (1..=column_count)
                .map(|index| index.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if column_count == 0 {
                format!("SELECT * FROM {}", quote_identifier(&name))
            } else {
                format!("SELECT * FROM {} ORDER BY {order}", quote_identifier(&name))
            }
        };
        let digest_columns = column_count + usize::from(has_rowid);
        let mut hash = Sha256::new();
        let mut rows_count = 0u64;
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            rows_count = rows_count.saturating_add(1);
            hash.update(rows_count.to_be_bytes());
            for index in 0..digest_columns {
                hash_value(&mut hash, row.get_ref(index)?);
            }
        }
        tables.insert(
            name,
            TableDigest {
                rows: rows_count,
                digest: format!("{:x}", hash.finalize()),
            },
        );
    }
    Ok(LogicalDigest {
        user_version,
        application_id,
        encoding,
        schema,
        tables,
    })
}

fn verify_database_integrity(connection: &Connection) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare("PRAGMA integrity_check")?;
    let mut rows = statement.query([])?;
    let mut rows_seen = 0usize;
    let mut ok = true;
    while let Some(row) = rows.next()? {
        rows_seen += 1;
        if rows_seen > 1 {
            ok = false;
            break;
        }
        let value: String = row.get(0)?;
        if value != "ok" {
            ok = false;
        }
    }
    if rows_seen != 1 {
        ok = false;
    }
    if !ok {
        return Ok(false);
    }
    let has_foreign_key_violation = connection
        .prepare("PRAGMA foreign_key_check")?
        .query([])?
        .next()?
        .is_some();
    Ok(!has_foreign_key_violation)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) mod test_faults {
    use super::FaultPoint;
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum FaultAction {
        Fail,
        CorruptCandidate,
        DivergeCandidate,
        DivergeRowidCandidate,
        InsecureCandidate,
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(crate) struct PeakObservation {
        pub(crate) snapshot_bytes: u64,
        pub(crate) candidate_full_bytes: u64,
        pub(crate) candidate_final_bytes: u64,
        pub(crate) cutover_candidate_bytes: u64,
        pub(crate) cutover_wal_before_bytes: u64,
        pub(crate) cutover_main_after_bytes: u64,
    }

    thread_local! {
        static PLAN: RefCell<Option<(FaultPoint, FaultAction)>> = const { RefCell::new(None) };
        static SPACE: Cell<Option<u64>> = const { Cell::new(None) };
        static PEAK: RefCell<PeakObservation> = const { RefCell::new(PeakObservation {
            snapshot_bytes: 0,
            candidate_full_bytes: 0,
            candidate_final_bytes: 0,
            cutover_candidate_bytes: 0,
            cutover_wal_before_bytes: 0,
            cutover_main_after_bytes: 0,
        }) };
    }

    pub(crate) struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            PLAN.with(|plan| *plan.borrow_mut() = None);
        }
    }

    pub(crate) struct SpaceGuard;

    impl Drop for SpaceGuard {
        fn drop(&mut self) {
            SPACE.with(|space| space.set(None));
        }
    }

    pub(crate) fn install(point: FaultPoint, action: FaultAction) -> FaultGuard {
        PLAN.with(|plan| *plan.borrow_mut() = Some((point, action)));
        FaultGuard
    }

    pub(crate) fn set_space_override(bytes: Option<u64>) -> SpaceGuard {
        SPACE.with(|space| space.set(bytes));
        SpaceGuard
    }

    pub(crate) fn space_override() -> Option<u64> {
        SPACE.with(Cell::get)
    }

    pub(crate) fn reset_peak() {
        PEAK.with(|peak| *peak.borrow_mut() = PeakObservation::default());
    }

    pub(crate) fn observe_snapshot(bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().snapshot_bytes = bytes);
    }

    pub(crate) fn observe_candidate_full(bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().candidate_full_bytes = bytes);
    }

    pub(crate) fn observe_candidate_final(bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().candidate_final_bytes = bytes);
    }

    pub(crate) fn observe_cutover_before(candidate_bytes: u64, wal_bytes: u64) {
        PEAK.with(|peak| {
            let mut peak = peak.borrow_mut();
            peak.cutover_candidate_bytes = candidate_bytes;
            peak.cutover_wal_before_bytes = wal_bytes;
        });
    }

    pub(crate) fn observe_cutover_after(main_bytes: u64) {
        PEAK.with(|peak| peak.borrow_mut().cutover_main_after_bytes = main_bytes);
    }

    pub(crate) fn peak_observation() -> PeakObservation {
        PEAK.with(|peak| *peak.borrow())
    }

    pub(crate) fn maybe_fault(
        point: FaultPoint,
        candidate: Option<&Path>,
    ) -> Result<(), &'static str> {
        let action = PLAN.with(|plan| {
            plan.borrow()
                .filter(|(expected, _)| *expected == point)
                .map(|(_, action)| action)
        });
        let Some(action) = action else {
            return Ok(());
        };
        match action {
            FaultAction::Fail => Err("injected compaction interruption"),
            FaultAction::CorruptCandidate if point == FaultPoint::AfterCandidateBuilt => {
                if let Some(path) = candidate {
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .open(path)
                        .and_then(|file| file.set_len(256));
                }
                Ok(())
            }
            FaultAction::DivergeCandidate if point == FaultPoint::AfterCandidateBuilt => {
                if let Some(path) = candidate
                    && let Ok(connection) = rusqlite::Connection::open(path)
                {
                    let _ = connection.execute(
                        "DELETE FROM agenturm_observations
                         WHERE rowid = (SELECT MIN(rowid) FROM agenturm_observations)",
                        [],
                    );
                }
                Ok(())
            }
            FaultAction::DivergeRowidCandidate if point == FaultPoint::AfterCandidateBuilt => {
                if let Some(path) = candidate
                    && let Ok(connection) = rusqlite::Connection::open(path)
                {
                    let _ = connection.execute(
                        "UPDATE agenturm_store_meta
                         SET rowid = rowid + 100000
                         WHERE key = 'format'",
                        [],
                    );
                }
                Ok(())
            }
            FaultAction::InsecureCandidate if point == FaultPoint::AfterCandidateBuilt => {
                if let Some(path) = candidate {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ =
                            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
mod test_faults {
    use super::FaultPoint;
    use std::path::Path;

    pub(crate) fn maybe_fault(
        _point: FaultPoint,
        _candidate: Option<&Path>,
    ) -> Result<(), &'static str> {
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::test_faults::{
        FaultAction, install as install_fault, peak_observation, reset_peak, set_space_override,
    };
    use super::*;
    use crate::{
        ObservationBatch, ObservationIdentity, ObservationKind, Store, StoredObservation,
        StoredScope,
    };
    use rusqlite::OpenFlags;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let base = Path::new("/tmp/opencode");
            let base = if base.is_dir() {
                base.to_path_buf()
            } else {
                std::env::temp_dir()
            };
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let root = base.join(format!(
                "agenturm-v2-b06-{label}-{}-{stamp}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            Self { root }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn add_padding(db: &Path, keep_bytes: usize, free_bytes: usize) {
        let connection = Connection::open(db).unwrap();
        connection
            .execute_batch("PRAGMA journal_mode=WAL;")
            .unwrap();
        if free_bytes > 0 {
            connection
                .execute(
                    "INSERT INTO agenturm_store_meta(key, value)
                     VALUES ('v2_b06_temporary_padding', zeroblob(?1))",
                    [free_bytes as i64],
                )
                .unwrap();
            connection
                .execute(
                    "DELETE FROM agenturm_store_meta WHERE key = 'v2_b06_temporary_padding'",
                    [],
                )
                .unwrap();
        }
        if keep_bytes > 0 {
            connection
                .execute(
                    "INSERT INTO agenturm_store_meta(key, value)
                     VALUES ('v2_b06_kept_padding', zeroblob(?1))",
                    [keep_bytes as i64],
                )
                .unwrap();
        }
        connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(connection);
    }

    fn commit_fixture_rows(store: &mut Store, rows: usize) {
        if rows == 0 {
            return;
        }
        let observations = (0..rows)
            .map(|index| StoredObservation {
                event_id: format!("event-{index:03}"),
                revision: 0,
                identity: ObservationIdentity {
                    scope: StoredScope::Session,
                    session_id: Some("session".into()),
                    worker_id: None,
                    turn_id: None,
                    operation_id: None,
                },
                observed_at_unix_ns: index as u64 + 1,
                kind: ObservationKind::Activity {
                    category: format!("fixture-row-{index:03}"),
                },
            })
            .collect::<Vec<_>>();
        let batch =
            ObservationBatch::new_deterministic("harness.fixture", None, "cursor-1", observations)
                .unwrap();
        store.commit_batch(&batch).unwrap();
    }

    fn create_named_database(
        scratch: &Scratch,
        name: &str,
        keep_bytes: usize,
        free_bytes: usize,
        rows: usize,
    ) -> PathBuf {
        let db = scratch.root.join(name);
        {
            let mut store = Store::open_collector(&db).unwrap();
            commit_fixture_rows(&mut store, rows);
        }
        if keep_bytes > 0 || free_bytes > 0 {
            add_padding(&db, keep_bytes, free_bytes);
        }
        db
    }

    fn create_database(
        scratch: &Scratch,
        keep_bytes: usize,
        free_bytes: usize,
        rows: usize,
    ) -> PathBuf {
        create_named_database(scratch, "history.sqlite", keep_bytes, free_bytes, rows)
    }

    fn sidecar_path(db: &Path, suffix: &str) -> PathBuf {
        let mut raw = db.as_os_str().to_os_string();
        raw.push(suffix);
        PathBuf::from(raw)
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn set_private_mode(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn create_wal_shm_fixture(scratch: &Scratch) -> PathBuf {
        let source_dir = scratch.root.join("wal-shm-source");
        fs::create_dir(&source_dir).unwrap();
        let source_db = source_dir.join("history.sqlite");
        let mut writer = Store::open_collector(&source_db).unwrap();
        commit_fixture_rows(&mut writer, 4);
        let source_wal = sidecar_path(&source_db, "-wal");
        let source_shm = sidecar_path(&source_db, "-shm");
        assert!(
            fs::metadata(&source_wal).unwrap().len() > 0,
            "source fixture must have uncheckpointed WAL frames"
        );
        assert!(
            fs::metadata(&source_shm).unwrap().len() > 0,
            "source fixture must have WAL shared memory"
        );
        let db = scratch.root.join("history.sqlite");
        let wal = sidecar_path(&db, "-wal");
        let shm = sidecar_path(&db, "-shm");
        fs::copy(&source_db, &db).unwrap();
        fs::copy(&source_wal, &wal).unwrap();
        fs::copy(&source_shm, &shm).unwrap();
        drop(writer);
        for path in [&db, &wal, &shm] {
            set_private_mode(path);
        }
        assert!(fs::metadata(&wal).unwrap().len() > 0);
        assert!(fs::metadata(&shm).unwrap().len() > 0);
        db
    }

    fn create_wal_heavy_fixture(scratch: &Scratch) -> PathBuf {
        let source_dir = scratch.root.join("wal-heavy-source");
        fs::create_dir(&source_dir).unwrap();
        let source_db = source_dir.join("history.sqlite");
        drop(Store::open_collector(&source_db).unwrap());
        let writer = Connection::open(&source_db).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        for index in 0..16 {
            let key = format!("v2_b06_wal_heavy_{index:02}");
            let value = "x".repeat(1024 * 1024);
            writer
                .execute(
                    "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, value],
                )
                .unwrap();
        }
        let source_wal = sidecar_path(&source_db, "-wal");
        let source_shm = sidecar_path(&source_db, "-shm");
        let source_main_bytes = fs::metadata(&source_db).unwrap().len();
        let source_wal_bytes = fs::metadata(&source_wal).unwrap().len();
        assert!(
            source_main_bytes < 2 * 1024 * 1024,
            "WAL-heavy main file must remain small: {source_main_bytes}"
        );
        assert!(
            source_wal_bytes >= 8 * 1024 * 1024,
            "WAL-heavy fixture must have a large uncheckpointed WAL: {source_wal_bytes}"
        );
        let db = scratch.root.join("history.sqlite");
        let wal = sidecar_path(&db, "-wal");
        let shm = sidecar_path(&db, "-shm");
        fs::copy(&source_db, &db).unwrap();
        fs::copy(&source_wal, &wal).unwrap();
        fs::copy(&source_shm, &shm).unwrap();
        drop(writer);
        fs::remove_dir_all(&source_dir).unwrap();
        for path in [&db, &wal, &shm] {
            set_private_mode(path);
        }
        assert!(fs::metadata(&db).unwrap().len() < 2 * 1024 * 1024);
        assert!(fs::metadata(&wal).unwrap().len() >= 8 * 1024 * 1024);
        assert!(fs::metadata(&shm).unwrap().len() > 0);
        db
    }

    fn remove_writer_lock(db: &Path) {
        let lock = db.parent().unwrap().join(format!(
            ".{}.agenturm-writer.lock",
            db.file_name().unwrap().to_string_lossy()
        ));
        let _ = fs::remove_file(lock);
    }

    fn database_digest(db: &Path) -> LogicalDigest {
        let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let digest = logical_digest(&connection).unwrap();
        assert!(verify_database_integrity(&connection).unwrap());
        digest
    }

    fn open_consistent(db: &Path, expected: &LogicalDigest) {
        let store = Store::open_read_only(db).unwrap();
        store.check_history_integrity().unwrap();
        drop(store);
        let connection = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert!(verify_database_integrity(&connection).unwrap());
        assert_eq!(logical_digest(&connection).unwrap(), *expected);
    }

    fn assert_no_staging(root: &Path) {
        let leftovers = fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".agenturm-compact-"))
            .collect::<Vec<_>>();
        assert!(
            leftovers.is_empty(),
            "staging directories remain: {leftovers:?}"
        );
    }

    #[derive(Debug, Eq, PartialEq)]
    enum EntryState {
        Dir { mode: u32 },
        File { mode: u32, len: u64, sha256: String },
    }

    fn directory_snapshot(root: &Path) -> BTreeMap<PathBuf, EntryState> {
        let mut result = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                let mode = entry_mode(&metadata);
                if metadata.is_dir() {
                    result.insert(relative, EntryState::Dir { mode });
                    pending.push(path);
                } else if metadata.is_file() {
                    result.insert(
                        relative,
                        EntryState::File {
                            mode,
                            len: metadata.len(),
                            sha256: sha256_file(&path),
                        },
                    );
                } else {
                    panic!("unexpected non-regular fixture entry {}", path.display());
                }
            }
        }
        result
    }

    fn sha256_file(path: &Path) -> String {
        let digest = Sha256::digest(fs::read(path).unwrap());
        format!("{digest:x}")
    }

    fn entry_mode(metadata: &fs::Metadata) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o777
    }

    #[test]
    fn v2_b06_dry_run() {
        let scratch = Scratch::new("dry-run");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        remove_writer_lock(&db);
        let digest = database_digest(&db);
        let before = directory_snapshot(&scratch.root);

        let report = compact_database(&db, true);
        assert_eq!(
            report.status,
            CompactionStatus::Ok,
            "{}",
            report.reason.as_deref().unwrap_or("missing reason")
        );
        assert_eq!(report.schema, COMPACTION_SCHEMA);
        assert!(report.dry_run);
        assert!(report.supported_local_mode);
        assert_eq!(report.owner_only_permissions, Some(true));
        assert_eq!(report.integrity_verified, Some(true));
        assert_eq!(report.logical_equivalence_verified, Some(true));
        assert!(report.before.as_ref().unwrap().main_bytes > 0);
        assert!(report.after.is_some());
        assert!(report.after_projected);
        assert_eq!(report.projection_note, Some(DRY_RUN_PROJECTION_NOTE));
        assert_eq!(
            directory_snapshot(&scratch.root),
            before,
            "dry-run mutated caller files"
        );
        assert_no_staging(&scratch.root);
        open_consistent(&db, &digest);

        let repeated = compact_database(&db, true);
        assert_eq!(
            repeated.status,
            CompactionStatus::Ok,
            "{}",
            repeated.reason.as_deref().unwrap_or("missing reason")
        );
        assert_eq!(repeated.before, report.before);
        assert_eq!(repeated.after, report.after);
        assert_eq!(directory_snapshot(&scratch.root), before);
        open_consistent(&db, &digest);

        // Positive control: a real compaction changes physical files and
        // preserves the logical history and owner-only permissions.
        let actual = compact_database(&db, false);
        assert_eq!(
            actual.status,
            CompactionStatus::Ok,
            "{}",
            actual.reason.as_deref().unwrap_or("missing reason")
        );
        assert!(!actual.dry_run);
        assert!(!actual.after_projected);
        assert!(actual.projection_note.is_none());
        let after = actual.after.as_ref().unwrap();
        assert!(after.total_bytes < actual.before.as_ref().unwrap().total_bytes);
        assert_eq!(entry_mode(&fs::metadata(&db).unwrap()), 0o600);
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_busy() {
        let scratch = Scratch::new("busy");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        let digest = database_digest(&db);
        let connection =
            Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        drop(connection);

        // Active cooperative writer lease: refused without touching history.
        {
            let writer = Store::open_collector(&db).unwrap();
            let report = compact_database(&db, false);
            assert_eq!(report.status, CompactionStatus::Error);
            let reason = report.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains("writer lease")
                    || reason.contains("busy")
                    || reason.contains("exclusive"),
                "unexpected busy reason: {reason}"
            );
            assert_no_staging(&scratch.root);
            writer.check_history_integrity().unwrap();
            drop(writer);
        }
        open_consistent(&db, &digest);

        // Unsafe active reader holding a SQLite read transaction: refused.
        let reader = Connection::open(&db).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let count: i64 = reader
            .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(count > 0);
        let main_before = fs::read(&db).unwrap();
        let report = compact_database(&db, false);
        assert_eq!(report.status, CompactionStatus::Error);
        let reason = report.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("busy") || reason.contains("exclusive") || reason.contains("reader"),
            "unexpected active-reader reason: {reason}"
        );
        assert_eq!(fs::read(&db).unwrap(), main_before);
        assert_no_staging(&scratch.root);
        reader.execute_batch("COMMIT").unwrap();
        drop(reader);
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_space() {
        let scratch = Scratch::new("space");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        remove_writer_lock(&db);
        let digest = database_digest(&db);
        let before = directory_snapshot(&scratch.root);

        let guard = set_space_override(Some(1));
        let report = compact_database(&db, false);
        assert_eq!(report.status, CompactionStatus::Error);
        let reason = report.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("free space"),
            "unexpected space reason: {reason}"
        );
        assert_eq!(report.free_space.sufficient, Some(false));
        assert!(
            report.free_space.required_bytes.unwrap() > report.free_space.available_bytes.unwrap()
        );
        assert_eq!(directory_snapshot(&scratch.root), before);
        assert_no_staging(&scratch.root);
        open_consistent(&db, &digest);

        // Dry-run checks free space on its temporary staging filesystem and
        // also fails before creating caller state when that space is low.
        let dry = compact_database(&db, true);
        assert_eq!(dry.status, CompactionStatus::Error);
        assert!(dry.reason.as_deref().unwrap_or("").contains("free space"));
        assert_eq!(directory_snapshot(&scratch.root), before);
        assert_no_staging(&scratch.root);
        drop(guard);

        // Positive control: available space allows a full compaction.
        let ok = compact_database(&db, false);
        assert_eq!(
            ok.status,
            CompactionStatus::Ok,
            "{}",
            ok.reason.as_deref().unwrap_or("missing reason")
        );
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_space_bound() {
        for label in ["free-page", "dense", "wal-heavy"] {
            let scratch = Scratch::new(&format!("space-bound-{label}"));
            let db = match label {
                "free-page" => create_database(&scratch, 0, 512 * 1024, 4),
                "dense" => create_database(&scratch, 1024 * 1024, 0, 4),
                _ => create_wal_heavy_fixture(&scratch),
            };
            let digest = database_digest(&db);
            if label == "free-page" {
                let free_pages: i64 =
                    Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .unwrap()
                        .pragma_query_value(None, "freelist_count", |row| row.get(0))
                        .unwrap();
                assert!(free_pages > 0, "free-page fixture must have free pages");
            }

            reset_peak();
            let dry = compact_database(&db, true);
            assert_eq!(
                dry.status,
                CompactionStatus::Ok,
                "{label} dry-run: {}",
                dry.reason.as_deref().unwrap_or("missing reason")
            );
            let dry_bound = dry.free_space.required_bytes.unwrap();
            let before = dry.before.clone().unwrap();
            if label == "wal-heavy" {
                assert!(before.main_bytes < 2 * 1024 * 1024);
                assert!(before.wal_bytes >= 8 * 1024 * 1024);
                assert!(before.wal_bytes > before.main_bytes * 4);
            }
            let dry_observation = peak_observation();
            let dry_observed_peak = dry_observation
                .snapshot_bytes
                .saturating_add(dry_observation.candidate_full_bytes)
                .saturating_add(dry_observation.candidate_final_bytes);
            assert!(dry_observation.snapshot_bytes > 0);
            assert!(dry_observation.candidate_full_bytes > 0);
            assert!(dry_observation.candidate_final_bytes > 0);
            assert!(
                dry_bound >= dry_observed_peak,
                "{label} dry-run bound {dry_bound} < observed peak {dry_observed_peak}"
            );
            assert_eq!(
                dry_bound,
                super::platform::test_required_dry_run_space(&before)
            );

            // Exactly the reported dry-run bound must be accepted.
            {
                let _space = set_space_override(Some(dry_bound));
                let dry_exact = compact_database(&db, true);
                assert_eq!(
                    dry_exact.status,
                    CompactionStatus::Ok,
                    "{label} dry-run exact bound: {}",
                    dry_exact.reason.as_deref().unwrap_or("missing reason")
                );
                assert_eq!(dry_exact.free_space.required_bytes, Some(dry_bound));
                assert_eq!(dry_exact.free_space.sufficient, Some(true));
            }

            let actual_bound = super::platform::test_required_candidate_space(&before);
            reset_peak();
            {
                let _space = set_space_override(Some(actual_bound));
                let actual = compact_database(&db, false);
                assert_eq!(
                    actual.status,
                    CompactionStatus::Ok,
                    "{label} actual exact bound: {}",
                    actual.reason.as_deref().unwrap_or("missing reason")
                );
                assert_eq!(actual.free_space.required_bytes, Some(actual_bound));
                assert_eq!(actual.free_space.sufficient, Some(true));
                let observation = peak_observation();
                let vacuum_peak = observation
                    .candidate_full_bytes
                    .saturating_add(observation.candidate_final_bytes);
                let wal_growth = observation
                    .cutover_wal_before_bytes
                    .saturating_sub(before.wal_bytes);
                let main_growth = observation
                    .cutover_main_after_bytes
                    .saturating_sub(before.main_bytes);
                let checkpoint_overlap_peak = observation
                    .cutover_candidate_bytes
                    .saturating_add(wal_growth)
                    .saturating_add(main_growth);
                let observed_peak = vacuum_peak.max(checkpoint_overlap_peak);
                assert!(observation.candidate_full_bytes > 0);
                assert!(observation.candidate_final_bytes > 0);
                assert!(observation.cutover_candidate_bytes > 0);
                assert!(observation.cutover_wal_before_bytes > 0);
                assert!(observation.cutover_main_after_bytes > 0);
                if label == "wal-heavy" {
                    assert!(
                        wal_growth >= 8 * 1024 * 1024,
                        "WAL-heavy cutover must append large WAL: {wal_growth}"
                    );
                    assert!(
                        main_growth >= 8 * 1024 * 1024,
                        "WAL-heavy checkpoint must grow main while candidate exists: {main_growth}"
                    );
                    assert!(
                        checkpoint_overlap_peak >= vacuum_peak,
                        "WAL-heavy peak must include checkpoint overlap: {checkpoint_overlap_peak} vs {vacuum_peak}"
                    );
                }
                assert!(
                    actual_bound >= observed_peak,
                    "{label} actual bound {actual_bound} < observed peak {observed_peak} (full={}, final={}, cutover_candidate={}, wal_growth={}, main_growth={})",
                    observation.candidate_full_bytes,
                    observation.candidate_final_bytes,
                    observation.cutover_candidate_bytes,
                    wal_growth,
                    main_growth
                );
            }
            open_consistent(&db, &digest);
        }
    }

    #[test]
    fn v2_b06_integrity() {
        let scratch = Scratch::new("integrity");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        let digest = database_digest(&db);
        let main_before = fs::read(&db).unwrap();

        // Positive control: a normal compaction succeeds.
        let baseline = compact_database(&db, false);
        assert_eq!(
            baseline.status,
            CompactionStatus::Ok,
            "{}",
            baseline.reason.as_deref().unwrap_or("missing reason")
        );
        open_consistent(&db, &digest);
        let main_before = fs::read(&db).unwrap_or(main_before);

        // Logical divergence in the candidate must be refused before cutover.
        {
            let _fault = install_fault(
                FaultPoint::AfterCandidateBuilt,
                FaultAction::DivergeCandidate,
            );
            let report = compact_database(&db, false);
            assert_eq!(report.status, CompactionStatus::Error);
            let reason = report.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains("logical equivalence"),
                "unexpected divergence reason: {reason}"
            );
            assert_eq!(fs::read(&db).unwrap(), main_before);
            assert_no_staging(&scratch.root);
            open_consistent(&db, &digest);
        }

        // Implicit rowid divergence in a rowid table must also be refused.
        {
            let _fault = install_fault(
                FaultPoint::AfterCandidateBuilt,
                FaultAction::DivergeRowidCandidate,
            );
            let report = compact_database(&db, false);
            assert_eq!(report.status, CompactionStatus::Error);
            let reason = report.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains("logical equivalence"),
                "unexpected rowid divergence reason: {reason}"
            );
            assert_eq!(fs::read(&db).unwrap(), main_before);
            assert_no_staging(&scratch.root);
            open_consistent(&db, &digest);
        }

        // Corrupt compacted candidate must be refused before cutover.
        {
            let _fault = install_fault(
                FaultPoint::AfterCandidateBuilt,
                FaultAction::CorruptCandidate,
            );
            let report = compact_database(&db, false);
            assert_eq!(report.status, CompactionStatus::Error);
            let reason = report.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains("candidate"),
                "unexpected corrupt candidate reason: {reason}"
            );
            assert_eq!(fs::read(&db).unwrap(), main_before);
            assert_no_staging(&scratch.root);
            open_consistent(&db, &digest);
        }

        // Deliberately corrupt original database: refused without rewriting it.
        let corrupt = scratch.root.join("corrupt.sqlite");
        fs::copy(&db, &corrupt).unwrap();
        let corrupted_bytes = {
            let connection = Connection::open(&corrupt).unwrap();
            connection
                .execute_batch("PRAGMA journal_mode=DELETE;")
                .unwrap();
            drop(connection);
            let metadata = fs::metadata(&corrupt).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&corrupt).unwrap();
            file.set_len((metadata.len() / 2).max(4096)).unwrap();
            drop(file);
            fs::read(&corrupt).unwrap()
        };
        let report = compact_database(&corrupt, false);
        assert_eq!(report.status, CompactionStatus::Error);
        assert_eq!(fs::read(&corrupt).unwrap(), corrupted_bytes);
        assert_no_staging(&scratch.root);
    }

    #[test]
    fn v2_b06_permissions() {
        let scratch = Scratch::new("permissions");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        let digest = database_digest(&db);
        let main_bytes = fs::read(&db).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        let report = compact_database(&db, false);
        assert_eq!(report.status, CompactionStatus::Error);
        assert_eq!(report.owner_only_permissions, Some(false));
        let reason = report.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("owner-only") || reason.contains("permission"),
            "unexpected permission reason: {reason}"
        );
        fs::set_permissions(&db, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&db).unwrap(), main_bytes);
        open_consistent(&db, &digest);

        // Candidate permissions are verified before cutover.
        {
            let _fault = install_fault(
                FaultPoint::AfterCandidateBuilt,
                FaultAction::InsecureCandidate,
            );
            let report = compact_database(&db, false);
            assert_eq!(report.status, CompactionStatus::Error);
            let reason = report.reason.as_deref().unwrap_or("");
            assert!(
                reason.contains("candidate") && reason.contains("owner-only"),
                "unexpected candidate permission reason: {reason}"
            );
            assert_eq!(fs::read(&db).unwrap(), main_bytes);
            assert_no_staging(&scratch.root);
            open_consistent(&db, &digest);
        }
        let ok = compact_database(&db, false);
        assert_eq!(
            ok.status,
            CompactionStatus::Ok,
            "{}",
            ok.reason.as_deref().unwrap_or("missing reason")
        );
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_interrupt() {
        let points = [
            FaultPoint::AfterSnapshotCopy,
            FaultPoint::DuringCandidateBackup,
            FaultPoint::AfterCandidateBuilt,
            FaultPoint::AfterCandidateVerified,
            FaultPoint::BeforeCutover,
            FaultPoint::DuringCutover,
            FaultPoint::AfterCutoverCommit,
            FaultPoint::AfterCutover,
        ];
        for point in points {
            let scratch = Scratch::new(&format!("interrupt-{point:?}"));
            let db = create_database(&scratch, 2 * 1024 * 1024, 512 * 1024, 4);
            let digest = database_digest(&db);
            let stale =
                super::platform::test_create_stale_staging(&db, &scratch.root, b"stale staging");
            assert!(stale.is_dir());
            {
                let _fault = install_fault(point, FaultAction::Fail);
                let report = compact_database(&db, false);
                assert_eq!(
                    report.status,
                    CompactionStatus::Error,
                    "fault point {point:?} did not interrupt: {:?}",
                    report.reason
                );
                assert_eq!(
                    report.reason.as_deref(),
                    Some("injected compaction interruption"),
                    "fault point {point:?} failed for wrong reason"
                );
            }
            assert_no_staging(&scratch.root);
            let reopened = Store::open(&db).unwrap();
            reopened.check_history_integrity().unwrap();
            drop(reopened);
            let connection =
                Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            assert!(
                verify_database_integrity(&connection).unwrap(),
                "fault point {point:?} left an inconsistent database"
            );
            assert_eq!(
                logical_digest(&connection).unwrap(),
                digest,
                "fault point {point:?} changed logical history"
            );
            drop(connection);
            let retry = compact_database(&db, false);
            assert_eq!(
                retry.status,
                CompactionStatus::Ok,
                "fault point {point:?} retry failed: {}",
                retry.reason.as_deref().unwrap_or("missing reason")
            );
            assert_no_staging(&scratch.root);
            open_consistent(&db, &digest);
        }
    }

    #[test]
    fn v2_b06_staging() {
        let scratch = Scratch::new("staging");
        let db = create_named_database(&scratch, "history-a.sqlite", 0, 512 * 1024, 4);
        let other_db = create_named_database(&scratch, "history-b.sqlite", 0, 256 * 1024, 2);
        let digest = database_digest(&db);

        let unrelated = scratch.root.join(".agenturm-compact-user-notes");
        fs::create_dir(&unrelated).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(unrelated.join("note.txt"), b"user note").unwrap();

        let other_staging = super::platform::test_create_stale_staging(
            &other_db,
            &scratch.root,
            b"other-database-staging",
        );
        let other_before = directory_snapshot(&other_staging);

        let own_stale = super::platform::test_create_stale_staging(
            &db,
            &scratch.root,
            &vec![b'x'; 4 * 1024 * 1024],
        );
        let own_name = own_stale
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let own_prefix = own_name.rsplitn(4, '-').nth(3).unwrap();
        let unmarked = scratch.root.join(format!("{own_prefix}-unmarked"));
        fs::create_dir(&unmarked).unwrap();
        fs::set_permissions(&unmarked, fs::Permissions::from_mode(0o700)).unwrap();
        write_private(&unmarked.join("note.txt"), b"unmarked tracking bytes");
        let caller_before = directory_snapshot(&scratch.root);
        let dry = compact_database(&db, true);
        assert_eq!(
            dry.status,
            CompactionStatus::Ok,
            "{}",
            dry.reason.as_deref().unwrap_or("missing reason")
        );
        assert!(dry.after_projected);
        assert!(own_stale.is_dir());
        assert!(unmarked.is_dir());
        assert_eq!(directory_snapshot(&scratch.root), caller_before);

        // The own stale staging bytes are accounted as reclaimable during
        // preflight, removed before the final under-lock space check, and
        // never cause unrelated or other-database staging to be removed.
        let guard = set_space_override(Some(1));
        let report = compact_database(&db, false);
        assert_eq!(report.status, CompactionStatus::Error);
        let reason = report.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("free space"),
            "unexpected staging space reason: {reason}"
        );
        assert!(
            !own_stale.exists(),
            "own marked stale staging was not cleaned"
        );
        assert!(
            unmarked.join("note.txt").is_file(),
            "unmarked same-prefix directory was removed"
        );
        assert_eq!(
            fs::read(unmarked.join("note.txt")).unwrap(),
            b"unmarked tracking bytes"
        );
        assert!(unrelated.join("note.txt").is_file());
        assert_eq!(fs::read(unrelated.join("note.txt")).unwrap(), b"user note");
        assert_eq!(entry_mode(&fs::metadata(&unrelated).unwrap()), 0o700);
        assert_eq!(directory_snapshot(&other_staging), other_before);
        open_consistent(&db, &digest);
        drop(guard);

        // Positive recovery: a new own stale marker is removed during a
        // successful retry while unrelated and other-DB staging survive.
        let own_stale_retry =
            super::platform::test_create_stale_staging(&db, &scratch.root, b"second stale");
        let ok = compact_database(&db, false);
        assert_eq!(
            ok.status,
            CompactionStatus::Ok,
            "{}",
            ok.reason.as_deref().unwrap_or("missing reason")
        );
        assert!(!own_stale_retry.exists());
        assert!(unmarked.join("note.txt").is_file());
        assert!(unrelated.join("note.txt").is_file());
        assert_eq!(fs::read(unrelated.join("note.txt")).unwrap(), b"user note");
        assert_eq!(directory_snapshot(&other_staging), other_before);
        let mut prefixed = fs::read_dir(&scratch.root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".agenturm-compact-"))
            .collect::<Vec<_>>();
        prefixed.sort();
        let mut expected = vec![
            ".agenturm-compact-user-notes".to_owned(),
            unmarked.file_name().unwrap().to_string_lossy().into_owned(),
            other_staging
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ];
        expected.sort();
        assert_eq!(
            prefixed, expected,
            "only unrelated and other-database staging may remain"
        );
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_projection() {
        let scratch = Scratch::new("projection");
        let db = create_wal_shm_fixture(&scratch);
        let digest = database_digest(&db);
        assert!(fs::metadata(sidecar_path(&db, "-wal")).unwrap().len() > 0);
        assert!(fs::metadata(sidecar_path(&db, "-shm")).unwrap().len() > 0);

        let dry = compact_database(&db, true);
        assert_eq!(
            dry.status,
            CompactionStatus::Ok,
            "{}",
            dry.reason.as_deref().unwrap_or("missing reason")
        );
        assert!(dry.dry_run);
        assert!(dry.after_projected);
        assert_eq!(dry.projection_note, Some(DRY_RUN_PROJECTION_NOTE));
        let before = dry.before.as_ref().unwrap();
        let projected = dry.after.as_ref().unwrap();
        assert!(before.wal_bytes > 0);
        assert!(before.shm_bytes > 0);
        assert_eq!(projected.wal_bytes, before.wal_bytes);
        assert_eq!(projected.shm_bytes, before.shm_bytes);
        assert_eq!(projected.journal_bytes, before.journal_bytes);
        assert_eq!(projected.other_sidecar_bytes, before.other_sidecar_bytes);
        assert!(projected.main_bytes > 0);

        let actual = compact_database(&db, false);
        assert_eq!(
            actual.status,
            CompactionStatus::Ok,
            "{}",
            actual.reason.as_deref().unwrap_or("missing reason")
        );
        assert!(!actual.dry_run);
        assert!(!actual.after_projected);
        assert!(actual.projection_note.is_none());
        let actual_after = actual.after.as_ref().unwrap();
        assert_eq!(actual_after.main_bytes, projected.main_bytes);
        assert!(
            actual_after.total_bytes <= projected.total_bytes,
            "dry-run projection overstated reclamation: projected={} actual={}",
            projected.total_bytes,
            actual_after.total_bytes
        );
        assert!(
            dry.reclaimed_bytes.unwrap() <= actual.reclaimed_bytes.unwrap(),
            "dry-run reclaimed bytes exceed actual: {:?} vs {:?}",
            dry.reclaimed_bytes,
            actual.reclaimed_bytes
        );
        open_consistent(&db, &digest);
    }

    #[test]
    fn v2_b06_sidecars() {
        let scratch = Scratch::new("sidecars");
        let db = create_database(&scratch, 0, 512 * 1024, 4);
        let sidecars: [(&str, &[u8]); 5] = [
            (
                "history.sqlite.workspace.sqlite",
                b"workspace-ledger-payload",
            ),
            ("history.sqlite.workspace.sqlite-wal", b"workspace-wal"),
            (
                "history.sqlite.workspace.sqlite-journal",
                b"workspace-journal",
            ),
            ("history.sqlite.reviews.sqlite", b"review-ledger-payload"),
            (
                "history.sqlite.desktop-attention.sqlite",
                b"desktop-attention-payload",
            ),
        ];
        let mut expected_sidecar_bytes = 0u64;
        let mut sidecar_states = BTreeMap::new();
        for (name, bytes) in sidecars {
            let path = scratch.root.join(name);
            write_private(&path, bytes);
            expected_sidecar_bytes += bytes.len() as u64;
            let metadata = fs::metadata(&path).unwrap();
            let digest = sha256_file(&path);
            sidecar_states.insert(path, (entry_mode(&metadata), digest));
        }
        let digest = database_digest(&db);
        let report = compact_database(&db, false);
        assert_eq!(
            report.status,
            CompactionStatus::Ok,
            "{}",
            report.reason.as_deref().unwrap_or("missing reason")
        );
        let before = report.before.as_ref().unwrap();
        let after = report.after.as_ref().unwrap();
        assert_eq!(before.other_sidecar_bytes, expected_sidecar_bytes);
        assert_eq!(after.other_sidecar_bytes, expected_sidecar_bytes);
        assert!(after.main_bytes < before.main_bytes);
        assert!(after.total_bytes < before.total_bytes);
        for (path, (mode, digest)) in sidecar_states {
            assert!(path.is_file(), "sidecar disappeared: {}", path.display());
            let metadata = fs::metadata(&path).unwrap();
            assert_eq!(entry_mode(&metadata), mode);
            assert_eq!(entry_mode(&metadata), 0o600);
            assert_eq!(sha256_file(&path), digest);
        }
        assert_no_staging(&scratch.root);
        open_consistent(&db, &digest);
    }
}
