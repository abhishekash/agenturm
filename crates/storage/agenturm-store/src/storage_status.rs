//! Read-only storage status for Agenturm V2.
//!
//! The status path snapshots the caller's main, WAL and rollback journal into
//! a private temporary directory, opens that private copy read-only, and uses
//! caller filesystem metadata plus cheap SQLite page pragmas. It never writes
//! or creates caller main, WAL, SHM or sidecar files, starts discovery, takes a
//! writer lease, runs a dbstat scan, checkpoints a live WAL, or emits paths,
//! identifiers or row content. Unknown measurements remain null with a fixed
//! reason.

use crate::storage_pressure::{StoragePressureStatus, storage_pressure_status};
use crate::storage_profile::{
    EffectiveLimit, EffectiveStorageProfile, LimitOrigin, STORAGE_PREFERENCES_METADATA_KEY,
    STORAGE_PROFILE_METADATA_KEY, StorageProfile, StorageProfileKind, StoreLifecycle,
};
use crate::{Store, StoreError};
use rusqlite::OptionalExtension;
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Versioned JSON contract for `agenturm storage status`.
pub const STORAGE_STATUS_SCHEMA: &str = "agenturm-storage-v2-status/1";

const SNAPSHOT_ATTEMPTS: usize = 3;
const SNAPSHOT_CHUNK_BYTES: usize = 1024 * 1024;
const MIB_BYTES: u64 = 1024 * 1024;
const NANOS_PER_SECOND: u64 = 1_000_000_000;
const NANOS_PER_HOUR: u64 = 60 * 60 * NANOS_PER_SECOND;
const NANOS_PER_DAY: u64 = 24 * NANOS_PER_HOUR;
const ACTIVE_LOGICAL_NOTE: &str = "Active logical SQLite pages include committed WAL frames and are not added to physical file totals.";
const DBSTAT_REASON: &str = "status uses cheap SQLite counters and does not run a dbstat scan";
const PINNED_EVIDENCE_REASON: &str = "explicit pinned-evidence storage is not tracked by the current schema; pinned-evidence bytes are unknown";
const PROTECTED_COVERAGE_REASON: &str = "registered protected sidecars are measured; pinned-evidence bytes are not tracked by the current schema";

/// Static labels for registered sidecars. Labels and suffixes mirror the A02
/// footprint profiler so both tools account for the same bytes.
const SIDECAR_SUFFIXES: [(&str, &str); 13] = [
    ("journal", "-journal"),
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

const WORKSPACE_LABELS: [&str; 4] = [
    "workspace_ledger",
    "workspace_ledger_wal",
    "workspace_ledger_shm",
    "workspace_ledger_journal",
];
const REVIEW_LABELS: [&str; 4] = [
    "review_ledger",
    "review_ledger_wal",
    "review_ledger_shm",
    "review_ledger_journal",
];
const DESKTOP_ATTENTION_LABELS: [&str; 4] = [
    "desktop_attention_ledger",
    "desktop_attention_ledger_wal",
    "desktop_attention_ledger_shm",
    "desktop_attention_ledger_journal",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageStatusKind {
    Ok,
    Missing,
    Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct StorageStatusReport {
    pub schema: &'static str,
    pub status: StorageStatusKind,
    pub reason: Option<String>,
    pub database: DatabaseStatus,
    pub files: FilesStatus,
    pub footprint: FootprintStatus,
    pub active_logical: ActiveLogicalStatus,
    pub profile: ProfileStatus,
    /// Saved user preference; distinct from the active profile above.
    pub saved_preferences: Option<StorageProfile>,
    pub saved_preferences_state: SavedPreferencesState,
    pub pressure: StoragePressureStatus,
    pub protected: ProtectedStatus,
    pub coverage: CoverageStatus,
    pub human: HumanBytes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedPreferencesState {
    Absent,
    Valid,
    Invalid,
    Unavailable,
}

#[derive(Clone, Debug, Serialize)]
pub struct DatabaseStatus {
    pub present: Option<bool>,
    pub read_only: Option<bool>,
    pub user_version: Option<u64>,
    pub journal_mode: Option<String>,
    pub page_size: Option<u64>,
    pub page_count: Option<u64>,
    pub free_pages: Option<u64>,
    pub used_pages: Option<u64>,
    pub sqlite_page_bytes: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FileSnapshot {
    pub present: Option<bool>,
    pub bytes: Option<u64>,
    pub allocated_bytes: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FilesStatus {
    pub main: FileSnapshot,
    pub wal: FileSnapshot,
    pub shm: FileSnapshot,
    pub sidecars: BTreeMap<&'static str, FileSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FootprintStatus {
    pub raw_allocation_bytes: Option<u64>,
    pub raw_allocation_reason: Option<String>,
    pub raw_allocation_includes: &'static [&'static str],
    pub disk_allocated_bytes: Option<u64>,
    pub disk_allocated_reason: Option<String>,
    pub main_file_bytes: Option<u64>,
    pub wal_file_bytes: Option<u64>,
    pub shm_file_bytes: Option<u64>,
    pub sidecar_bytes: Option<u64>,
    pub sqlite_page_bytes: Option<u64>,
    pub used_page_bytes: Option<u64>,
    pub free_page_bytes: Option<u64>,
    pub page_reason: Option<String>,
    pub physical_savings_bytes: Option<u64>,
    pub physical_savings_reason: Option<String>,
    pub wal_accounting: WalAccountingStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct WalAccountingStatus {
    pub journal_mode: Option<String>,
    pub wal_bytes_in_raw_allocation: Option<bool>,
    pub wal_frames_in_sqlite_page_count: Option<bool>,
    pub double_counted: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActiveLogicalStatus {
    pub sqlite_page_bytes: Option<u64>,
    pub used_page_bytes: Option<u64>,
    pub reusable_pages: Option<u64>,
    pub reusable_page_bytes: Option<u64>,
    pub includes_wal_frames: Option<bool>,
    pub reason: Option<String>,
    pub note: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileState {
    LegacyUnmanaged,
    ProfileSelected,
    Invalid,
    Unavailable,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileStatus {
    pub state: ProfileState,
    pub managed: Option<bool>,
    pub profile: Option<StorageProfileKind>,
    pub version: Option<u32>,
    pub reason: Option<String>,
    pub limits: LimitsStatus,
    pub protected_categories: ProtectedCategoriesStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct LimitsStatus {
    pub max_bytes: ByteLimitStatus,
    pub operations: AgeLimitStatus,
    pub telemetry: AgeLimitStatus,
    pub host_detail: AgeLimitStatus,
    pub summaries: AgeLimitStatus,
    pub daily_totals: AgeLimitStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct ByteLimitStatus {
    pub bytes: Option<u64>,
    pub mib: Option<String>,
    pub unlimited: Option<bool>,
    pub origin: Option<LimitOrigin>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgeLimitStatus {
    pub age_ns: Option<u64>,
    pub human: Option<String>,
    pub unlimited: Option<bool>,
    pub origin: Option<LimitOrigin>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedCategoriesStatus {
    pub saved_tasks: ProtectedCategoryStatus,
    pub pinned_evidence: ProtectedCategoryStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedCategoryStatus {
    pub unlimited: Option<bool>,
    pub origin: Option<LimitOrigin>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedStatus {
    pub known_protected_bytes: Option<u64>,
    pub reason: Option<String>,
    pub complete: bool,
    pub coverage_reason: Option<String>,
    pub subset_of_physical_total: bool,
    pub components: ProtectedComponentsStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedComponentsStatus {
    pub saved_tasks: ProtectedComponentStatus,
    pub review_state: ProtectedComponentStatus,
    pub desktop_attention_state: ProtectedComponentStatus,
    pub pinned_evidence: ProtectedComponentStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedComponentStatus {
    pub bytes: Option<u64>,
    pub mib: Option<String>,
    pub present: Option<bool>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CoverageStatus {
    pub physical: PhysicalCoverageStatus,
    pub logical: LogicalCoverageStatus,
    pub protected: ProtectedCoverageStatus,
}

#[derive(Clone, Debug, Serialize)]
pub struct PhysicalCoverageStatus {
    pub complete: bool,
    pub reason: Option<String>,
    pub file_sizes_complete: bool,
    pub disk_allocation_complete: bool,
    pub includes: &'static [&'static str],
    pub unknown_files: Vec<&'static str>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogicalCoverageStatus {
    pub complete: bool,
    pub reason: Option<String>,
    pub counters: &'static [&'static str],
    pub dbstat_requested: bool,
    pub dbstat_scanned: bool,
    pub dbstat_reason: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProtectedCoverageStatus {
    pub complete: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct HumanBytes {
    pub unit: &'static str,
    pub raw_allocation: Option<String>,
    pub disk_allocated: Option<String>,
    pub main_file: Option<String>,
    pub wal_file: Option<String>,
    pub shm_file: Option<String>,
    pub known_sidecars: Option<String>,
    pub sqlite_pages: Option<String>,
    pub used_pages: Option<String>,
    pub reusable_pages: Option<String>,
    pub known_protected: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MainState {
    Missing,
    Error(&'static str),
    Regular,
}

struct OpenedMeasurements {
    user_version: u64,
    journal_mode: String,
    page_size: u64,
    page_count: u64,
    free_pages: u64,
    profile_metadata: Option<String>,
    preferences_metadata: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    size: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<SystemTime>,
}

impl FileIdentity {
    fn from_metadata(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
                size: metadata.len(),
                mtime: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                size: metadata.len(),
                modified: metadata.modified().ok(),
            }
        }
    }

    fn size(self) -> u64 {
        self.size
    }
}

struct CollectedFiles {
    files: FilesStatus,
    main_state: MainState,
    main_identity: Option<FileIdentity>,
    wal_identity: Option<FileIdentity>,
    journal_identity: Option<FileIdentity>,
}

struct SnapshotFailure;

struct PrivateSnapshotDir {
    path: PathBuf,
}

static SNAPSHOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

impl PrivateSnapshotDir {
    fn create() -> Option<Self> {
        let base = std::env::temp_dir();
        for _ in 0..64 {
            let sequence = SNAPSHOT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let path = base.join(format!(
                "agenturm-storage-status-{}-{stamp}-{sequence}",
                std::process::id()
            ));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Some(Self { path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            }
        }
        None
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateSnapshotDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

enum ExpectedSnapshotFile {
    Absent,
    Present(FileIdentity),
}

/// Inspects one explicit existing database path without creating caller state.
pub fn inspect_storage_status(path: &Path) -> StorageStatusReport {
    let mut collected = collect_files(path);
    match collected.main_state {
        MainState::Missing => {
            return unavailable_report(
                StorageStatusKind::Missing,
                "database path does not exist",
                collected.files,
            );
        }
        MainState::Error(reason) => {
            return unavailable_report(StorageStatusKind::Error, reason, collected.files);
        }
        MainState::Regular => {}
    }
    for attempt in 0..SNAPSHOT_ATTEMPTS {
        if attempt > 0 {
            collected = collect_files(path);
            match collected.main_state {
                MainState::Missing => {
                    return unavailable_report(
                        StorageStatusKind::Missing,
                        "database path does not exist",
                        collected.files,
                    );
                }
                MainState::Error(reason) => {
                    return unavailable_report(StorageStatusKind::Error, reason, collected.files);
                }
                MainState::Regular => {}
            }
        }
        let Some(temp) = PrivateSnapshotDir::create() else {
            return unavailable_report(
                StorageStatusKind::Error,
                "private snapshot directory is unavailable",
                collected.files,
            );
        };
        let snapshot_db = match create_consistent_snapshot(path, &collected, &temp) {
            Ok(snapshot_db) => snapshot_db,
            Err(SnapshotFailure) => continue,
        };
        return match read_measurements(&snapshot_db) {
            Ok(opened) => ok_report(collected.files, opened),
            Err(reason) => unavailable_report(StorageStatusKind::Error, reason, collected.files),
        };
    }
    unavailable_report(
        StorageStatusKind::Error,
        "database snapshot could not be created consistently",
        collected.files,
    )
}

fn collect_files(path: &Path) -> CollectedFiles {
    let (main, main_state, main_identity) = main_snapshot(path);
    let (wal, wal_identity) = sidecar_snapshot(&suffixed(path, "-wal"));
    let (shm, _) = sidecar_snapshot(&suffixed(path, "-shm"));
    let mut sidecars = BTreeMap::new();
    let mut journal_identity = None;
    for (label, suffix) in SIDECAR_SUFFIXES {
        let (snapshot, identity) = sidecar_snapshot(&suffixed(path, suffix));
        if label == "journal" {
            journal_identity = identity;
        }
        sidecars.insert(label, snapshot);
    }
    CollectedFiles {
        files: FilesStatus {
            main,
            wal,
            shm,
            sidecars,
        },
        main_state,
        main_identity,
        wal_identity,
        journal_identity,
    }
}

fn main_snapshot(path: &Path) -> (FileSnapshot, MainState, Option<FileIdentity>) {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => (
            FileSnapshot {
                present: Some(false),
                bytes: None,
                allocated_bytes: None,
                reason: Some("database path does not exist".into()),
            },
            MainState::Missing,
            None,
        ),
        Err(_) => (
            FileSnapshot {
                present: None,
                bytes: None,
                allocated_bytes: None,
                reason: Some("database path could not be inspected".into()),
            },
            MainState::Error("database path could not be inspected"),
            None,
        ),
        Ok(metadata) if !metadata.is_file() => (
            FileSnapshot {
                present: Some(false),
                bytes: None,
                allocated_bytes: None,
                reason: Some("database path is not a regular file".into()),
            },
            MainState::Error("database path is not a regular file"),
            None,
        ),
        Ok(metadata) => {
            let (allocated_bytes, reason) = disk_allocation(&metadata);
            (
                FileSnapshot {
                    present: Some(true),
                    bytes: Some(metadata.len()),
                    allocated_bytes,
                    reason,
                },
                MainState::Regular,
                Some(FileIdentity::from_metadata(&metadata)),
            )
        }
    }
}

fn sidecar_snapshot(path: &Path) -> (FileSnapshot, Option<FileIdentity>) {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => (
            FileSnapshot {
                present: Some(false),
                bytes: Some(0),
                allocated_bytes: Some(0),
                reason: None,
            },
            None,
        ),
        Err(_) => (
            FileSnapshot {
                present: None,
                bytes: None,
                allocated_bytes: None,
                reason: Some("known sidecar could not be inspected".into()),
            },
            None,
        ),
        Ok(metadata) if !metadata.is_file() => (
            FileSnapshot {
                present: Some(true),
                bytes: None,
                allocated_bytes: None,
                reason: Some("known sidecar is not a regular file".into()),
            },
            None,
        ),
        Ok(metadata) => {
            let (allocated_bytes, reason) = disk_allocation(&metadata);
            (
                FileSnapshot {
                    present: Some(true),
                    bytes: Some(metadata.len()),
                    allocated_bytes,
                    reason,
                },
                Some(FileIdentity::from_metadata(&metadata)),
            )
        }
    }
}

fn create_consistent_snapshot(
    source_db: &Path,
    collected: &CollectedFiles,
    temp: &PrivateSnapshotDir,
) -> Result<PathBuf, SnapshotFailure> {
    if collected.main_state != MainState::Regular {
        return Err(SnapshotFailure);
    }
    let main_identity = collected.main_identity.ok_or(SnapshotFailure)?;
    let main_expected = expected_snapshot_file(&collected.files.main, Some(main_identity))?;
    let ExpectedSnapshotFile::Present(main_identity) = main_expected else {
        return Err(SnapshotFailure);
    };
    let wal_expected = expected_snapshot_file(&collected.files.wal, collected.wal_identity)?;
    let journal_snapshot = collected
        .files
        .sidecars
        .get("journal")
        .ok_or(SnapshotFailure)?;
    let journal_expected = expected_snapshot_file(journal_snapshot, collected.journal_identity)?;

    let snapshot_db = temp.path().join("snapshot.sqlite");
    copy_snapshot_file(source_db, &snapshot_db, main_identity)?;
    copy_optional_snapshot_file(source_db, "-wal", &snapshot_db, "-wal", &wal_expected)?;
    copy_optional_snapshot_file(
        source_db,
        "-journal",
        &snapshot_db,
        "-journal",
        &journal_expected,
    )?;
    verify_source_file(source_db, &main_expected)?;
    verify_source_file(&suffixed(source_db, "-wal"), &wal_expected)?;
    verify_source_file(&suffixed(source_db, "-journal"), &journal_expected)?;
    Ok(snapshot_db)
}

fn expected_snapshot_file(
    snapshot: &FileSnapshot,
    identity: Option<FileIdentity>,
) -> Result<ExpectedSnapshotFile, SnapshotFailure> {
    match (snapshot.present, snapshot.bytes, identity) {
        (Some(false), Some(0), None) => Ok(ExpectedSnapshotFile::Absent),
        (Some(true), Some(size), Some(identity)) if identity.size() == size => {
            Ok(ExpectedSnapshotFile::Present(identity))
        }
        _ => Err(SnapshotFailure),
    }
}

fn copy_optional_snapshot_file(
    source_db: &Path,
    source_suffix: &str,
    snapshot_db: &Path,
    snapshot_suffix: &str,
    expected: &ExpectedSnapshotFile,
) -> Result<(), SnapshotFailure> {
    match expected {
        ExpectedSnapshotFile::Absent => Ok(()),
        ExpectedSnapshotFile::Present(identity) => copy_snapshot_file(
            &suffixed(source_db, source_suffix),
            &suffixed(snapshot_db, snapshot_suffix),
            *identity,
        ),
    }
}

fn verify_source_file(path: &Path, expected: &ExpectedSnapshotFile) -> Result<(), SnapshotFailure> {
    match expected {
        ExpectedSnapshotFile::Absent => match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            _ => Err(SnapshotFailure),
        },
        ExpectedSnapshotFile::Present(identity) => match fs::symlink_metadata(path) {
            Ok(metadata)
                if metadata.is_file() && FileIdentity::from_metadata(&metadata) == *identity =>
            {
                Ok(())
            }
            _ => Err(SnapshotFailure),
        },
    }
}

fn copy_snapshot_file(
    source: &Path,
    destination: &Path,
    expected: FileIdentity,
) -> Result<(), SnapshotFailure> {
    let mut input = open_source_read_only(source).map_err(|_| SnapshotFailure)?;
    let before = input.metadata().map_err(|_| SnapshotFailure)?;
    if !before.is_file() || FileIdentity::from_metadata(&before) != expected {
        return Err(SnapshotFailure);
    }
    let mut output = create_snapshot_file(destination).map_err(|_| SnapshotFailure)?;
    let mut buffer = vec![0u8; SNAPSHOT_CHUNK_BYTES];
    loop {
        let read = input.read(&mut buffer).map_err(|_| SnapshotFailure)?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| SnapshotFailure)?;
    }
    output.flush().map_err(|_| SnapshotFailure)?;
    let after = input.metadata().map_err(|_| SnapshotFailure)?;
    if FileIdentity::from_metadata(&after) != FileIdentity::from_metadata(&before) {
        return Err(SnapshotFailure);
    }
    let current = fs::symlink_metadata(source).map_err(|_| SnapshotFailure)?;
    if !current.is_file()
        || FileIdentity::from_metadata(&current) != FileIdentity::from_metadata(&before)
    {
        return Err(SnapshotFailure);
    }
    Ok(())
}

fn open_source_read_only(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options.open(path)
}

fn create_snapshot_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    options.open(path)
}

#[cfg(unix)]
fn disk_allocation(metadata: &Metadata) -> (Option<u64>, Option<String>) {
    use std::os::unix::fs::MetadataExt;
    match metadata.blocks().checked_mul(512) {
        Some(bytes) => (Some(bytes), None),
        None => (
            None,
            Some("disk allocation exceeds the supported range".into()),
        ),
    }
}

#[cfg(not(unix))]
fn disk_allocation(_metadata: &Metadata) -> (Option<u64>, Option<String>) {
    (
        None,
        Some("disk allocation is unavailable on this platform".into()),
    )
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut raw: OsString = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

fn read_measurements(path: &Path) -> Result<OpenedMeasurements, &'static str> {
    let store = Store::open_read_only(path).map_err(classify_open_error)?;
    let transaction = store
        .connection
        .unchecked_transaction()
        .map_err(|_| "database could not be read in read-only mode")?;
    let read_integer = |name: &str| -> Result<u64, &'static str> {
        let value: i64 = transaction
            .pragma_query_value(None, name, |row| row.get(0))
            .map_err(|_| "database could not be read in read-only mode")?;
        u64::try_from(value).map_err(|_| "database page measurements are unavailable")
    };
    let user_version = read_integer("user_version")?;
    let page_size = read_integer("page_size")?;
    let page_count = read_integer("page_count")?;
    let free_pages = read_integer("freelist_count")?;
    if page_size == 0 || free_pages > page_count {
        return Err("database page measurements are unavailable");
    }
    let journal_mode: String = transaction
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(|_| "database could not be read in read-only mode")?;
    if !journal_mode.is_ascii() || journal_mode.len() > 32 {
        return Err("database could not be read in read-only mode");
    }
    let journal_mode = journal_mode.to_ascii_lowercase();
    let profile_metadata = transaction
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [STORAGE_PROFILE_METADATA_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| "database could not be read in read-only mode")?;
    let preferences_metadata = transaction
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [STORAGE_PREFERENCES_METADATA_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| "database could not be read in read-only mode")?;
    drop(transaction);
    Ok(OpenedMeasurements {
        user_version,
        journal_mode,
        page_size,
        page_count,
        free_pages,
        profile_metadata,
        preferences_metadata,
    })
}

fn classify_open_error(error: StoreError) -> &'static str {
    match error {
        StoreError::UnsupportedSchema(_) => "database schema version is not supported",
        StoreError::UnrecognizedDatabase => "database is not a recognized Agenturm store",
        _ => "database could not be read in read-only mode",
    }
}

fn ok_report(files: FilesStatus, opened: OpenedMeasurements) -> StorageStatusReport {
    let used_pages = opened.page_count - opened.free_pages;
    let sqlite_page_bytes = opened.page_count.checked_mul(opened.page_size);
    let used_page_bytes = used_pages.checked_mul(opened.page_size);
    let free_page_bytes = opened.free_pages.checked_mul(opened.page_size);
    let page_reason =
        if sqlite_page_bytes.is_none() || used_page_bytes.is_none() || free_page_bytes.is_none() {
            Some("SQLite page measurements exceed the supported range".to_owned())
        } else {
            None
        };
    let wal_frames_in_page_count = opened.journal_mode == "wal"
        && files.wal.present == Some(true)
        && files.wal.bytes.is_some_and(|bytes| bytes > 0);
    let footprint = ok_footprint(
        &files,
        &opened,
        sqlite_page_bytes,
        used_page_bytes,
        free_page_bytes,
        page_reason.clone(),
        wal_frames_in_page_count,
    );
    let database = DatabaseStatus {
        present: Some(true),
        read_only: Some(true),
        user_version: Some(opened.user_version),
        journal_mode: Some(opened.journal_mode.clone()),
        page_size: Some(opened.page_size),
        page_count: Some(opened.page_count),
        free_pages: Some(opened.free_pages),
        used_pages: Some(used_pages),
        sqlite_page_bytes,
        reason: page_reason.clone(),
    };
    let active_logical = ActiveLogicalStatus {
        sqlite_page_bytes,
        used_page_bytes,
        reusable_pages: Some(opened.free_pages),
        reusable_page_bytes: free_page_bytes,
        includes_wal_frames: Some(wal_frames_in_page_count),
        reason: page_reason.clone(),
        note: ACTIVE_LOGICAL_NOTE,
    };
    let profile = profile_status(opened.profile_metadata.as_deref());
    let (saved_preferences, saved_preferences_state) = match opened.preferences_metadata.as_deref()
    {
        None => (None, SavedPreferencesState::Absent),
        Some(encoded) => match StorageProfile::from_json(encoded) {
            Ok(profile) => (Some(profile), SavedPreferencesState::Valid),
            Err(_) => (None, SavedPreferencesState::Invalid),
        },
    };
    let pressure = pressure_for_profile(footprint.raw_allocation_bytes, &profile.limits.max_bytes);
    let protected = ok_protected(&files);
    let coverage = CoverageStatus {
        physical: physical_coverage(&files, &footprint),
        logical: LogicalCoverageStatus {
            complete: page_reason.is_none(),
            reason: page_reason.clone(),
            counters: &[
                "user_version",
                "journal_mode",
                "page_size",
                "page_count",
                "freelist_count",
            ],
            dbstat_requested: false,
            dbstat_scanned: false,
            dbstat_reason: DBSTAT_REASON,
        },
        protected: ProtectedCoverageStatus {
            complete: protected.complete,
            reason: protected.coverage_reason.clone(),
        },
    };
    let human = human_bytes(&footprint, &protected);
    StorageStatusReport {
        schema: STORAGE_STATUS_SCHEMA,
        status: StorageStatusKind::Ok,
        reason: None,
        database,
        files,
        footprint,
        active_logical,
        profile,
        saved_preferences,
        saved_preferences_state,
        pressure,
        protected,
        coverage,
        human,
    }
}

fn pressure_for_profile(
    measured_bytes: Option<u64>,
    limit: &ByteLimitStatus,
) -> StoragePressureStatus {
    match limit.unlimited {
        Some(true) => storage_pressure_status(measured_bytes, None),
        Some(false) => match limit.bytes {
            Some(budget_bytes) => storage_pressure_status(measured_bytes, Some(budget_bytes)),
            None => unknown_budget_pressure(measured_bytes),
        },
        None => unknown_budget_pressure(measured_bytes),
    }
}

fn unknown_budget_pressure(measured_bytes: Option<u64>) -> StoragePressureStatus {
    StoragePressureStatus {
        level: crate::storage_pressure::StoragePressureLevel::Unknown,
        measured_bytes,
        budget_bytes: None,
        overage_bytes: None,
        reason: Some("budget_unavailable".to_owned()),
    }
}

fn ok_footprint(
    files: &FilesStatus,
    opened: &OpenedMeasurements,
    sqlite_page_bytes: Option<u64>,
    used_page_bytes: Option<u64>,
    free_page_bytes: Option<u64>,
    page_reason: Option<String>,
    wal_frames_in_page_count: bool,
) -> FootprintStatus {
    let (raw_allocation_bytes, raw_allocation_reason) = raw_allocation(files);
    let (disk_allocated_bytes, disk_allocated_reason) = disk_allocation_total(files);
    let sidecar_bytes = sum_file_bytes(files.sidecars.values().map(|file| file.bytes));
    FootprintStatus {
        raw_allocation_bytes,
        raw_allocation_reason,
        raw_allocation_includes: &["main", "wal", "shm", "known_sidecars"],
        disk_allocated_bytes,
        disk_allocated_reason,
        main_file_bytes: files.main.bytes,
        wal_file_bytes: files.wal.bytes,
        shm_file_bytes: files.shm.bytes,
        sidecar_bytes,
        sqlite_page_bytes,
        used_page_bytes,
        free_page_bytes,
        page_reason,
        physical_savings_bytes: None,
        physical_savings_reason: Some(
            "free pages are reusable without an explicit compaction; status does not reclaim them"
                .to_owned(),
        ),
        wal_accounting: WalAccountingStatus {
            journal_mode: Some(opened.journal_mode.clone()),
            wal_bytes_in_raw_allocation: Some(files.wal.present != Some(false)),
            wal_frames_in_sqlite_page_count: Some(wal_frames_in_page_count),
            double_counted: false,
            reason: None,
        },
    }
}

fn raw_allocation(files: &FilesStatus) -> (Option<u64>, Option<String>) {
    if files.main.bytes.is_none() {
        return (
            None,
            Some(
                files
                    .main
                    .reason
                    .clone()
                    .unwrap_or_else(|| "main database size is unavailable".into()),
            ),
        );
    }
    let values = std::iter::once(files.main.bytes)
        .chain(std::iter::once(files.wal.bytes))
        .chain(std::iter::once(files.shm.bytes))
        .chain(files.sidecars.values().map(|file| file.bytes));
    let mut total = 0u64;
    for value in values {
        let Some(value) = value else {
            return (
                None,
                Some("one or more known file sizes are unavailable".into()),
            );
        };
        let Some(next) = total.checked_add(value) else {
            return (None, Some("file total exceeds the supported range".into()));
        };
        total = next;
    }
    (Some(total), None)
}

fn disk_allocation_total(files: &FilesStatus) -> (Option<u64>, Option<String>) {
    let values = std::iter::once(files.main.allocated_bytes)
        .chain(std::iter::once(files.wal.allocated_bytes))
        .chain(std::iter::once(files.shm.allocated_bytes))
        .chain(files.sidecars.values().map(|file| file.allocated_bytes));
    let mut total = 0u64;
    for value in values {
        let Some(value) = value else {
            return (
                None,
                Some("disk allocation is unavailable for one or more files".into()),
            );
        };
        let Some(next) = total.checked_add(value) else {
            return (
                None,
                Some("disk allocation exceeds the supported range".into()),
            );
        };
        total = next;
    }
    (Some(total), None)
}

fn sum_file_bytes(values: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    let mut total = 0u64;
    for value in values {
        let value = value?;
        total = total.checked_add(value)?;
    }
    Some(total)
}

fn physical_coverage(files: &FilesStatus, footprint: &FootprintStatus) -> PhysicalCoverageStatus {
    let mut unknown_files = Vec::new();
    if files.main.bytes.is_none() {
        unknown_files.push("main");
    }
    if files.wal.bytes.is_none() {
        unknown_files.push("wal");
    }
    if files.shm.bytes.is_none() {
        unknown_files.push("shm");
    }
    for (label, file) in &files.sidecars {
        if file.bytes.is_none() {
            unknown_files.push(label);
        }
    }
    let file_sizes_complete = footprint.raw_allocation_bytes.is_some();
    let disk_allocation_complete = footprint.disk_allocated_bytes.is_some();
    let reason = if !file_sizes_complete {
        footprint.raw_allocation_reason.clone()
    } else if !disk_allocation_complete {
        footprint.disk_allocated_reason.clone()
    } else {
        None
    };
    PhysicalCoverageStatus {
        complete: file_sizes_complete && disk_allocation_complete,
        reason,
        file_sizes_complete,
        disk_allocation_complete,
        includes: &["main", "wal", "shm", "known_sidecars"],
        unknown_files,
    }
}

fn profile_status(metadata: Option<&str>) -> ProfileStatus {
    match StorageProfile::resolve_metadata(metadata, StoreLifecycle::ExistingHistory) {
        Ok(effective) => {
            if metadata.is_none() {
                let reason = "no storage profile metadata; legacy history remains unlimited";
                let mut profile = profile_from_effective(
                    effective,
                    ProfileState::LegacyUnmanaged,
                    Some(false),
                    Some(reason.to_owned()),
                );
                for mut limit in profile.limits.all_mut() {
                    limit.set_unlimited_origin(LimitOrigin::Legacy, Some(reason));
                }
                profile
            } else {
                profile_from_effective(effective, ProfileState::ProfileSelected, Some(true), None)
            }
        }
        Err(_) => invalid_profile("stored storage profile metadata is invalid"),
    }
}

fn profile_from_effective(
    effective: EffectiveStorageProfile,
    state: ProfileState,
    managed: Option<bool>,
    reason: Option<String>,
) -> ProfileStatus {
    ProfileStatus {
        state,
        managed,
        profile: effective.profile,
        version: Some(effective.version),
        reason,
        limits: LimitsStatus {
            max_bytes: byte_limit(effective.max_bytes),
            operations: age_limit(effective.operations),
            telemetry: age_limit(effective.telemetry),
            host_detail: age_limit(effective.host_detail),
            summaries: age_limit(effective.summaries),
            daily_totals: age_limit(effective.daily_totals),
        },
        protected_categories: protected_categories(),
    }
}

fn invalid_profile(reason: &str) -> ProfileStatus {
    ProfileStatus {
        state: ProfileState::Invalid,
        managed: None,
        profile: None,
        version: None,
        reason: Some(reason.to_owned()),
        limits: LimitsStatus::unavailable(Some(reason)),
        protected_categories: protected_categories(),
    }
}

fn unavailable_profile(reason: &str) -> ProfileStatus {
    ProfileStatus {
        state: ProfileState::Unavailable,
        managed: None,
        profile: None,
        version: None,
        reason: Some("storage database is unavailable".to_owned()),
        limits: LimitsStatus::unavailable(Some(reason)),
        protected_categories: protected_categories(),
    }
}

fn protected_categories() -> ProtectedCategoriesStatus {
    let category = ProtectedCategoryStatus {
        unlimited: Some(true),
        origin: Some(LimitOrigin::Protected),
        reason: Some("protected categories are never age-eligible".to_owned()),
    };
    ProtectedCategoriesStatus {
        saved_tasks: category.clone(),
        pinned_evidence: category,
    }
}

impl LimitsStatus {
    fn unavailable(reason: Option<&str>) -> Self {
        let reason = reason.map(str::to_owned);
        Self {
            max_bytes: ByteLimitStatus::unavailable(reason.clone()),
            operations: AgeLimitStatus::unavailable(reason.clone()),
            telemetry: AgeLimitStatus::unavailable(reason.clone()),
            host_detail: AgeLimitStatus::unavailable(reason.clone()),
            summaries: AgeLimitStatus::unavailable(reason.clone()),
            daily_totals: AgeLimitStatus::unavailable(reason),
        }
    }

    fn all_mut(&mut self) -> [LimitView<'_>; 6] {
        [
            LimitView::Byte(&mut self.max_bytes),
            LimitView::Age(&mut self.operations),
            LimitView::Age(&mut self.telemetry),
            LimitView::Age(&mut self.host_detail),
            LimitView::Age(&mut self.summaries),
            LimitView::Age(&mut self.daily_totals),
        ]
    }
}

enum LimitView<'a> {
    Byte(&'a mut ByteLimitStatus),
    Age(&'a mut AgeLimitStatus),
}

impl LimitView<'_> {
    fn set_unlimited_origin(&mut self, origin: LimitOrigin, reason: Option<&str>) {
        match self {
            Self::Byte(limit) => {
                limit.bytes = None;
                limit.mib = None;
                limit.unlimited = Some(true);
                limit.origin = Some(origin);
                limit.reason = reason.map(str::to_owned);
            }
            Self::Age(limit) => {
                limit.age_ns = None;
                limit.human = None;
                limit.unlimited = Some(true);
                limit.origin = Some(origin);
                limit.reason = reason.map(str::to_owned);
            }
        }
    }
}

impl ByteLimitStatus {
    fn unavailable(reason: Option<String>) -> Self {
        Self {
            bytes: None,
            mib: None,
            unlimited: None,
            origin: None,
            reason,
        }
    }
}

impl AgeLimitStatus {
    fn unavailable(reason: Option<String>) -> Self {
        Self {
            age_ns: None,
            human: None,
            unlimited: None,
            origin: None,
            reason,
        }
    }
}

fn byte_limit(limit: EffectiveLimit) -> ByteLimitStatus {
    match limit.value {
        Some(bytes) => ByteLimitStatus {
            bytes: Some(bytes),
            mib: Some(human_mib(bytes)),
            unlimited: Some(false),
            origin: Some(limit.origin),
            reason: None,
        },
        None => ByteLimitStatus {
            bytes: None,
            mib: None,
            unlimited: Some(true),
            origin: Some(limit.origin),
            reason: Some(limit_none_reason(limit.origin)),
        },
    }
}

fn age_limit(limit: EffectiveLimit) -> AgeLimitStatus {
    match limit.value {
        Some(age_ns) => AgeLimitStatus {
            age_ns: Some(age_ns),
            human: Some(human_age(age_ns)),
            unlimited: Some(false),
            origin: Some(limit.origin),
            reason: None,
        },
        None => AgeLimitStatus {
            age_ns: None,
            human: None,
            unlimited: Some(true),
            origin: Some(limit.origin),
            reason: Some(limit_none_reason(limit.origin)),
        },
    }
}

fn limit_none_reason(origin: LimitOrigin) -> String {
    match origin {
        LimitOrigin::Profile => "selected profile leaves this limit unlimited".into(),
        LimitOrigin::Override => "explicit override selects unlimited".into(),
        LimitOrigin::Legacy => "legacy unmanaged history remains unlimited".into(),
        LimitOrigin::Default => "new managed store has no qualified profile yet".into(),
        LimitOrigin::Protected => "protected categories are never age-eligible".into(),
    }
}

fn ok_protected(files: &FilesStatus) -> ProtectedStatus {
    let saved_tasks = protected_group(files, &WORKSPACE_LABELS);
    let review_state = protected_group(files, &REVIEW_LABELS);
    let desktop_attention_state = protected_group(files, &DESKTOP_ATTENTION_LABELS);
    let pinned_evidence = ProtectedComponentStatus {
        bytes: None,
        mib: None,
        present: None,
        reason: Some(PINNED_EVIDENCE_REASON.to_owned()),
    };
    let known_protected_bytes = sum_file_bytes([
        saved_tasks.bytes,
        review_state.bytes,
        desktop_attention_state.bytes,
    ]);
    let reason = if known_protected_bytes.is_none() {
        Some("one or more known protected sidecar sizes are unavailable".to_owned())
    } else {
        None
    };
    ProtectedStatus {
        known_protected_bytes,
        reason,
        complete: false,
        coverage_reason: Some(PROTECTED_COVERAGE_REASON.to_owned()),
        subset_of_physical_total: true,
        components: ProtectedComponentsStatus {
            saved_tasks,
            review_state,
            desktop_attention_state,
            pinned_evidence,
        },
    }
}

fn protected_group(files: &FilesStatus, labels: &[&'static str]) -> ProtectedComponentStatus {
    let snapshots = labels
        .iter()
        .filter_map(|label| files.sidecars.get(label))
        .collect::<Vec<_>>();
    let present = if snapshots
        .iter()
        .any(|snapshot| snapshot.present == Some(true))
    {
        Some(true)
    } else if snapshots
        .iter()
        .all(|snapshot| snapshot.present == Some(false))
    {
        Some(false)
    } else {
        None
    };
    let reason = snapshots
        .iter()
        .find_map(|snapshot| snapshot.reason.clone());
    match sum_file_bytes(snapshots.iter().map(|snapshot| snapshot.bytes)) {
        Some(bytes) => ProtectedComponentStatus {
            bytes: Some(bytes),
            mib: Some(human_mib(bytes)),
            present,
            reason: None,
        },
        None => ProtectedComponentStatus {
            bytes: None,
            mib: None,
            present,
            reason: Some(reason.unwrap_or_else(|| {
                "one or more known protected sidecar sizes are unavailable".into()
            })),
        },
    }
}

fn unavailable_protected(reason: &str) -> ProtectedStatus {
    let component = ProtectedComponentStatus {
        bytes: None,
        mib: None,
        present: None,
        reason: Some("storage database is unavailable".into()),
    };
    ProtectedStatus {
        known_protected_bytes: None,
        reason: Some(reason.to_owned()),
        complete: false,
        coverage_reason: Some(
            "protected bytes are unavailable while the storage database is missing or unreadable"
                .into(),
        ),
        subset_of_physical_total: true,
        components: ProtectedComponentsStatus {
            saved_tasks: component.clone(),
            review_state: component.clone(),
            desktop_attention_state: component,
            pinned_evidence: ProtectedComponentStatus {
                bytes: None,
                mib: None,
                present: None,
                reason: Some(PINNED_EVIDENCE_REASON.to_owned()),
            },
        },
    }
}

fn unavailable_report(
    status: StorageStatusKind,
    reason: &'static str,
    files: FilesStatus,
) -> StorageStatusReport {
    let database = DatabaseStatus {
        present: files.main.present,
        read_only: None,
        user_version: None,
        journal_mode: None,
        page_size: None,
        page_count: None,
        free_pages: None,
        used_pages: None,
        sqlite_page_bytes: None,
        reason: Some(reason.to_owned()),
    };
    let footprint = FootprintStatus {
        raw_allocation_bytes: None,
        raw_allocation_reason: Some(reason.to_owned()),
        raw_allocation_includes: &["main", "wal", "shm", "known_sidecars"],
        disk_allocated_bytes: None,
        disk_allocated_reason: Some(reason.to_owned()),
        main_file_bytes: files.main.bytes,
        wal_file_bytes: files.wal.bytes,
        shm_file_bytes: files.shm.bytes,
        sidecar_bytes: None,
        sqlite_page_bytes: None,
        used_page_bytes: None,
        free_page_bytes: None,
        page_reason: Some(reason.to_owned()),
        physical_savings_bytes: None,
        physical_savings_reason: Some(reason.to_owned()),
        wal_accounting: WalAccountingStatus {
            journal_mode: None,
            wal_bytes_in_raw_allocation: None,
            wal_frames_in_sqlite_page_count: None,
            double_counted: false,
            reason: Some(reason.to_owned()),
        },
    };
    let active_logical = ActiveLogicalStatus {
        sqlite_page_bytes: None,
        used_page_bytes: None,
        reusable_pages: None,
        reusable_page_bytes: None,
        includes_wal_frames: None,
        reason: Some(reason.to_owned()),
        note: ACTIVE_LOGICAL_NOTE,
    };
    let profile = unavailable_profile(reason);
    let pressure = storage_pressure_status(None, None);
    let protected = unavailable_protected(reason);
    let coverage = CoverageStatus {
        physical: PhysicalCoverageStatus {
            complete: false,
            reason: Some(reason.to_owned()),
            file_sizes_complete: false,
            disk_allocation_complete: false,
            includes: &["main", "wal", "shm", "known_sidecars"],
            unknown_files: unknown_files(&files),
        },
        logical: LogicalCoverageStatus {
            complete: false,
            reason: Some(reason.to_owned()),
            counters: &[
                "user_version",
                "journal_mode",
                "page_size",
                "page_count",
                "freelist_count",
            ],
            dbstat_requested: false,
            dbstat_scanned: false,
            dbstat_reason: DBSTAT_REASON,
        },
        protected: ProtectedCoverageStatus {
            complete: false,
            reason: protected.coverage_reason.clone(),
        },
    };
    let human = human_bytes(&footprint, &protected);
    StorageStatusReport {
        schema: STORAGE_STATUS_SCHEMA,
        status,
        reason: Some(reason.to_owned()),
        database,
        files,
        footprint,
        active_logical,
        profile,
        saved_preferences: None,
        saved_preferences_state: SavedPreferencesState::Unavailable,
        pressure,
        protected,
        coverage,
        human,
    }
}

fn unknown_files(files: &FilesStatus) -> Vec<&'static str> {
    let mut unknown = Vec::new();
    if files.main.bytes.is_none() {
        unknown.push("main");
    }
    if files.wal.bytes.is_none() {
        unknown.push("wal");
    }
    if files.shm.bytes.is_none() {
        unknown.push("shm");
    }
    for (label, file) in &files.sidecars {
        if file.bytes.is_none() {
            unknown.push(label);
        }
    }
    unknown
}

fn human_bytes(footprint: &FootprintStatus, protected: &ProtectedStatus) -> HumanBytes {
    HumanBytes {
        unit: "MiB",
        raw_allocation: footprint.raw_allocation_bytes.map(human_mib),
        disk_allocated: footprint.disk_allocated_bytes.map(human_mib),
        main_file: footprint.main_file_bytes.map(human_mib),
        wal_file: footprint.wal_file_bytes.map(human_mib),
        shm_file: footprint.shm_file_bytes.map(human_mib),
        known_sidecars: footprint.sidecar_bytes.map(human_mib),
        sqlite_pages: footprint.sqlite_page_bytes.map(human_mib),
        used_pages: footprint.used_page_bytes.map(human_mib),
        reusable_pages: footprint.free_page_bytes.map(human_mib),
        known_protected: protected.known_protected_bytes.map(human_mib),
    }
}

fn human_mib(bytes: u64) -> String {
    format!("{:.3} MiB", bytes as f64 / MIB_BYTES as f64)
}

fn human_age(age_ns: u64) -> String {
    if age_ns.is_multiple_of(NANOS_PER_DAY) {
        format!("{} days", age_ns / NANOS_PER_DAY)
    } else if age_ns.is_multiple_of(NANOS_PER_HOUR) {
        format!("{} hours", age_ns / NANOS_PER_HOUR)
    } else if age_ns.is_multiple_of(NANOS_PER_SECOND) {
        format!("{} seconds", age_ns / NANOS_PER_SECOND)
    } else {
        format!("{age_ns} ns")
    }
}

#[cfg(test)]
mod storage_pressure_profile_tests {
    use super::{ProfileState, pressure_for_profile, profile_status};
    use crate::storage_pressure::StoragePressureLevel;

    #[test]
    fn v2_f02_invalid_profile_has_unknown_pressure_but_preserves_measurement() {
        let profile = profile_status(Some("not-valid-profile-json"));
        assert_eq!(profile.state, ProfileState::Invalid);
        assert_eq!(profile.limits.max_bytes.unlimited, None);

        let pressure = pressure_for_profile(Some(1234), &profile.limits.max_bytes);
        assert_eq!(pressure.level, StoragePressureLevel::Unknown);
        assert_eq!(pressure.measured_bytes, Some(1234));
        assert_eq!(pressure.budget_bytes, None);
        assert_eq!(pressure.reason.as_deref(), Some("budget_unavailable"));
    }

    #[test]
    fn v2_f02_legacy_explicit_unlimited_profile_stays_unlimited() {
        let profile = profile_status(None);
        assert_eq!(profile.state, ProfileState::LegacyUnmanaged);
        assert_eq!(profile.limits.max_bytes.unlimited, Some(true));

        let pressure = pressure_for_profile(Some(1234), &profile.limits.max_bytes);
        assert_eq!(pressure.level, StoragePressureLevel::Unlimited);
        assert_eq!(pressure.measured_bytes, Some(1234));
    }
}
