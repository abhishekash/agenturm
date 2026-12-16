//! Read-only selected Codex metadata and shared Unix file-identity checks.
//!
//! The Codex SQL reader, generic snapshot guard, and descriptor-relative
//! regular-file primitives are available on Linux and macOS.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use rusqlite::{Connection, OpenFlags, OptionalExtension};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::fs::{Mode, OFlags, open, openat};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::ffi::OsStr;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs::{File, Metadata};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::ffi::OsStrExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::fs::MetadataExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::{Component, Path, PathBuf};

#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_FIELD_BYTES: usize = 4096;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_THREADS: usize = 256;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_COLUMNS: usize = 128;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_CODEX_STATE_DATABASE_BYTES: u64 = 1024 * 1024 * 1024;
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_CODEX_STATE_COMPANION_BYTES: u64 = 512 * 1024 * 1024;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Default)]
pub struct CodexThreadMetadata {
    pub rollout_path: Option<String>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub cwd: Option<String>,
    pub agent_nickname: Option<String>,
    pub agent_role: Option<String>,
    pub agent_path: Option<String>,
    pub model_provider: Option<String>,
    pub updated_at_ms: Option<i64>,
}

/// Returns selected columns only. SQLite is denied writable file and
/// shared-memory handles. An unavailable WAL read mark is a normal failure.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn read_codex_thread_metadata(
    path: &Path,
    sessions: &BTreeSet<String>,
) -> rusqlite::Result<BTreeMap<String, CodexThreadMetadata>> {
    if !path.is_absolute() || sessions.len() > MAX_THREADS {
        return Err(rusqlite::Error::InvalidPath(path.into()));
    }
    let mut uri = String::from("file:");
    for byte in path.as_os_str().as_bytes() {
        use std::fmt::Write;
        write!(uri, "%{byte:02X}").expect("writing to String cannot fail");
    }
    uri.push_str("?mode=ro&readonly_shm=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut connection = Connection::open_with_flags(uri, flags)?;
    connection.busy_timeout(std::time::Duration::from_millis(60))?;
    connection.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;",
    )?;
    let transaction = connection.transaction()?;
    let ordinary_table = transaction
        .query_row(
            "SELECT 1 FROM pragma_table_list WHERE schema='main' AND name='threads' AND type='table'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !ordinary_table {
        return Ok(BTreeMap::new());
    }
    let mut columns = transaction
        .prepare("SELECT name, pk, hidden FROM pragma_table_xinfo('threads','main') LIMIT ?1")?;
    let mut column_rows = columns.query([MAX_COLUMNS + 1])?;
    let mut readable = BTreeSet::new();
    let mut indexed_id = false;
    while let Some(row) = column_rows.next()? {
        let name: String = row.get(0)?;
        let pk: i32 = row.get(1)?;
        let hidden: i32 = row.get(2)?;
        if hidden == 0 {
            indexed_id |= name == "id" && pk == 1;
            readable.insert(name);
        }
        if readable.len() > MAX_COLUMNS {
            return Ok(BTreeMap::new());
        }
    }
    if !indexed_id || !readable.contains("rollout_path") {
        return Ok(BTreeMap::new());
    }
    let fields = [
        "rollout_path",
        "title",
        "name",
        "cwd",
        "agent_nickname",
        "agent_role",
        "agent_path",
        "model_provider",
        "updated_at_ms",
        "updated_at",
    ];
    const DISPLAY_TITLE: &str = "
        CASE WHEN typeof(title) = 'text' AND length(trim(title)) > 0 AND
            (first_user_message IS NULL OR (
                typeof(first_user_message) = 'text' AND (
                    length(trim(first_user_message)) = 0 OR (
                        instr(trim(first_user_message), trim(title)) <> 1 AND
                        instr(trim(title), trim(first_user_message)) <> 1
                    )
                )
            ))
        THEN title END";
    let selected = fields.map(|name| match name {
        "title" if readable.contains("title") && readable.contains("first_user_message") => {
            DISPLAY_TITLE
        }
        "title" => "NULL",
        name if readable.contains(name) => name,
        _ => "NULL",
    });
    let sql = format!(
        "SELECT {} FROM main.threads WHERE id=?1 LIMIT 2",
        selected.join(", ")
    );
    let mut rows = transaction.prepare(&sql)?;
    let mut result = BTreeMap::new();
    for session in sessions {
        let mut query = rows.query([session])?;
        let value = match query.next()? {
            Some(row) => {
                let get = |column| {
                    row.get_ref(column)
                        .ok()?
                        .as_str()
                        .ok()
                        .filter(|value| value.len() <= MAX_FIELD_BYTES)
                        .map(str::to_owned)
                };
                CodexThreadMetadata {
                    rollout_path: get(0),
                    title: get(1),
                    name: get(2),
                    cwd: get(3),
                    agent_nickname: get(4),
                    agent_role: get(5),
                    agent_path: get(6),
                    model_provider: get(7),
                    updated_at_ms: row.get::<_, Option<i64>>(8).ok().flatten().or_else(|| {
                        row.get::<_, Option<i64>>(9)
                            .ok()
                            .flatten()?
                            .checked_mul(1000)
                    }),
                }
            }
            None => continue,
        };
        if query.next()?.is_none() {
            result.insert(session.clone(), value);
        }
    }
    Ok(result)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
struct CodexStateMembers {
    database: FileIdentity,
    wal: Option<FileIdentity>,
    shm: Option<FileIdentity>,
    journal: Option<FileIdentity>,
}

/// Delivery-time proof for one authorized Codex `state_5.sqlite` read.
///
/// The proof binds the main database's exact [`FileIdentity`] and the file
/// epochs (device and inode) of WAL, SHM and journal companions that existed
/// when the snapshot was collected. [`Self::revalidate`] re-opens the same
/// absolute `state_5.sqlite` path through [`RegularFile::open_no_follow`],
/// rejects non-regular, multiply linked, linked or oversized members, rejects
/// a replaced or mutated main database, and rejects replaced existing
/// companions or a non-empty journal. A WAL/SHM file that existed at
/// collection may advance in place within the size limit (same database
/// epoch); a new safe WAL/SHM may appear on that same unchanged database.
/// Companion bytes are intentionally not compared on every delivery, matching
/// the OpenCode roster proof, and same-user metadata forging is outside this
/// trust boundary. Does not claim the database is reader-authorized; the
/// caller must supply the authorized absolute Codex home.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodexStateProof {
    path: PathBuf,
    members: CodexStateMembers,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl CodexStateProof {
    /// Deterministically revalidate the same database and companions at
    /// delivery without creating, repairing or mutating any file.
    pub fn revalidate(&self) -> bool {
        let Some(current) = inspect_codex_state(&self.path) else {
            return false;
        };
        current.database == self.members.database
            && same_file_epoch(self.members.wal, current.wal)
            && same_file_epoch(self.members.shm, current.shm)
            && same_file_epoch(self.members.journal, current.journal)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug)]
pub struct CodexStateSnapshot {
    proof: CodexStateProof,
    metadata: BTreeMap<String, CodexThreadMetadata>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl CodexStateSnapshot {
    /// Selected requested-ID metadata read under this snapshot's proof.
    pub fn metadata(&self) -> &BTreeMap<String, CodexThreadMetadata> {
        &self.metadata
    }

    pub fn proof(&self) -> &CodexStateProof {
        &self.proof
    }

    /// Revalidate this snapshot's state database and companions at delivery.
    pub fn revalidate(&self) -> bool {
        self.proof.revalidate()
    }

    pub fn into_parts(self) -> (CodexStateProof, BTreeMap<String, CodexThreadMetadata>) {
        (self.proof, self.metadata)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn companion_path(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn validate_codex_state_path(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name() == Some(OsStr::new("state_5.sqlite"))
        && path.components().next() == Some(Component::RootDir)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn inspect_companion(
    path: &Path,
    suffix: &str,
    must_be_empty: bool,
) -> Option<Option<FileIdentity>> {
    let companion = companion_path(path, suffix);
    match RegularFile::open_no_follow(&companion) {
        Ok(file) => {
            let identity = file.identity();
            if identity.length() > MAX_CODEX_STATE_COMPANION_BYTES
                || (must_be_empty && identity.length() != 0)
            {
                return None;
            }
            Some(Some(identity))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn inspect_codex_state(path: &Path) -> Option<CodexStateMembers> {
    if !validate_codex_state_path(path) {
        return None;
    }
    let database = RegularFile::open_no_follow(path).ok()?;
    let database_identity = database.identity();
    if database_identity.length() > MAX_CODEX_STATE_DATABASE_BYTES {
        return None;
    }
    Some(CodexStateMembers {
        database: database_identity,
        wal: inspect_companion(path, "-wal", false)?,
        shm: inspect_companion(path, "-shm", false)?,
        journal: inspect_companion(path, "-journal", true)?,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn same_file_epoch(expected: Option<FileIdentity>, current: Option<FileIdentity>) -> bool {
    match expected {
        Some(expected) => current.is_some_and(|current| {
            expected.device() == current.device() && expected.inode() == current.inode()
        }),
        None => true,
    }
}

/// Read selected Codex state metadata under a validated, descriptor-relative
/// no-follow state proof. Returns `None` when the state database, companions
/// or SQL read are unavailable, unsafe, busy or change during the read; a
/// valid state with an unsupported schema returns an empty metadata map.
/// Existing [`read_codex_thread_metadata`] behavior is unchanged.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn read_codex_state_snapshot(
    path: &Path,
    sessions: &BTreeSet<String>,
) -> Option<CodexStateSnapshot> {
    let before = inspect_codex_state(path)?;
    let metadata = read_codex_thread_metadata(path, sessions).ok()?;
    let after = inspect_codex_state(path)?;
    if before != after {
        return None;
    }
    Some(CodexStateSnapshot {
        proof: CodexStateProof {
            path: path.to_path_buf(),
            members: before,
        },
        metadata,
    })
}

/// Device, inode and mutation stamp of one singly linked regular file.
///
/// The stamp includes size, modification and change times. Equality checks all
/// fields; use [`Self::matches`] to re-stat the same open descriptor, or reopen
/// with [`RegularFile::open_no_follow`] and compare the fresh identity at
/// delivery rather than checking then reopening an untrusted path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FileIdentity {
    /// Captures identity and mutation stamp from an already open descriptor.
    pub fn from_file(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Self::from_metadata(&metadata)
    }

    /// Captures identity and mutation stamp from metadata of one regular file.
    pub fn from_metadata(metadata: &Metadata) -> io::Result<Self> {
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source must be a singly linked regular file",
            ));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            length: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    /// Re-stats this exact open descriptor and compares identity and mutation
    /// stamp without reopening the path.
    pub fn matches(&self, file: &File) -> bool {
        file.metadata()
            .ok()
            .is_some_and(|metadata| self.matches_metadata(&metadata))
    }

    /// Compares metadata from the same descriptor with this identity and stamp.
    pub fn matches_metadata(&self, metadata: &Metadata) -> bool {
        metadata.is_file()
            && metadata.nlink() == 1
            && self.device == metadata.dev()
            && self.inode == metadata.ino()
            && self.length == metadata.len()
            && self.modified == (metadata.mtime(), metadata.mtime_nsec())
            && self.changed == (metadata.ctime(), metadata.ctime_nsec())
    }

    pub const fn device(&self) -> u64 {
        self.device
    }

    pub const fn inode(&self) -> u64 {
        self.inode
    }

    pub const fn length(&self) -> u64 {
        self.length
    }

    pub const fn modified(&self) -> (i64, i64) {
        self.modified
    }

    pub const fn changed(&self) -> (i64, i64) {
        self.changed
    }
}

/// One singly linked regular file opened descriptor-relative from `/` without
/// following any symlinked path component, with identity from that descriptor.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
pub struct RegularFile {
    file: File,
    identity: FileIdentity,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl RegularFile {
    /// Opens an absolute path component by component and refuses symlinked
    /// descendants, non-regular files (including FIFOs without blocking) and
    /// multiply linked files. Input size, line and byte limits stay with the
    /// caller; this primitive never reads file contents.
    pub fn open_no_follow(path: &Path) -> io::Result<Self> {
        let invalid_path = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "file path must be absolute and contain only normal components",
            )
        };
        let mut components = path.components();
        if components.next() != Some(Component::RootDir) {
            return Err(invalid_path());
        }
        let mut names = Vec::new();
        for component in components {
            let Component::Normal(name) = component else {
                return Err(invalid_path());
            };
            names.push(name);
        }
        let Some((last, directories)) = names.split_last() else {
            return Err(invalid_path());
        };
        let directory_flags =
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut directory = open("/", directory_flags, Mode::empty()).map_err(io::Error::from)?;
        for name in directories {
            directory = openat(&directory, *name, directory_flags, Mode::empty())
                .map_err(io::Error::from)?;
        }
        let member_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let fd = openat(&directory, *last, member_flags, Mode::empty()).map_err(io::Error::from)?;
        let file = File::from(fd);
        let identity = FileIdentity::from_file(&file)?;
        Ok(Self { file, identity })
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// Re-checks the already open descriptor without reopening its path.
    pub fn is_unchanged(&self) -> bool {
        self.identity.matches(&self.file)
    }

    pub fn into_parts(self) -> (File, FileIdentity) {
        (self.file, self.identity)
    }
}

impl super::Store {
    /// Ensure a local roster metadata projection still belongs to this exact
    /// retained read incarnation and a valid history watermark.
    pub fn verify_native_context_snapshot(
        &self,
        snapshot: agenturm_kernel::ReadSnapshot,
    ) -> super::Result<()> {
        let transaction = self.connection.unchecked_transaction()?;
        super::retention::resolve_read_snapshot(&transaction, Some(snapshot)).map(|_| ())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let prefix = std::env::temp_dir().join(format!(
                "agenturm-codex-native-context-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&prefix).unwrap();
            // Darwin's `/var` temp alias is a symlink to `/private/var`.
            // Resolve this trusted test root before SQLite's NOFOLLOW open;
            // keep any deliberately linked database member below it intact.
            let prefix = prefix.canonicalize().unwrap();
            Self(prefix)
        }

        fn snapshot(&self) -> BTreeMap<OsString, Vec<u8>> {
            fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| {
                    let path = entry.unwrap().path();
                    (
                        path.file_name().unwrap().to_owned(),
                        fs::read(path).unwrap(),
                    )
                })
                .collect()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn create_threads(path: &Path, schema: &str, rows: &str) -> Connection {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(&format!("{schema}; {rows}"))
            .unwrap();
        connection
    }

    #[test]
    fn reads_requested_metadata_from_old_and_new_schemas() {
        let scratch = Scratch::new();
        let old_path = scratch.0.join("old.sqlite");
        let _old = create_threads(
            &old_path,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT,
                first_user_message TEXT, cwd TEXT, updated_at INTEGER
            )",
            "INSERT INTO threads VALUES
                ('old', '/rollouts/old.jsonl', 'Old title', 'different prompt',
                 '/work/old', 1234),
                ('not-requested', '/rollouts/private.jsonl', 'Private', 'Private prompt',
                 '/private', 5678)",
        );
        let old = read_codex_thread_metadata(&old_path, &["old".to_owned()].into()).unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(
            old["old"].rollout_path.as_deref(),
            Some("/rollouts/old.jsonl")
        );
        assert_eq!(old["old"].title.as_deref(), Some("Old title"));
        assert_eq!(old["old"].cwd.as_deref(), Some("/work/old"));
        assert_eq!(old["old"].updated_at_ms, Some(1_234_000));
        assert!(old["old"].name.is_none());
        assert!(old["old"].model_provider.is_none());

        let new_path = scratch.0.join("state #5?metadata.sqlite");
        let _new = create_threads(
            &new_path,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, name TEXT, cwd TEXT,
                agent_nickname TEXT, agent_role TEXT, agent_path TEXT, model_provider TEXT,
                updated_at_ms INTEGER, updated_at INTEGER, first_user_message TEXT
            )",
            "INSERT INTO threads VALUES
                ('exact', '/rollouts/exact.jsonl', 'Session title', 'Session name',
                 '/work/project', 'Worker A', 'Backend', 'root/a', 'local', 2000, 99,
                 'private body'),
                ('prompt-title', '/rollouts/prompt.jsonl', 'What is my secret?',
                 'Custom session name', '/work/private', NULL, NULL, NULL, NULL, 3000, 3,
                 'What is my secret? and more private text'),
                ('unrelated', '/rollouts/unrelated.jsonl', 'Unrelated', NULL, NULL,
                 NULL, NULL, NULL, NULL, 4000, 4, 'unrelated prompt')",
        );
        let requested = ["exact".to_owned(), "prompt-title".to_owned()].into();
        let before = scratch.snapshot();
        let new = read_codex_thread_metadata(&new_path, &requested).unwrap();
        assert_eq!(new.len(), 2);
        assert!(!new.contains_key("unrelated"));
        assert_eq!(new["exact"].title.as_deref(), Some("Session title"));
        assert_eq!(new["exact"].name.as_deref(), Some("Session name"));
        assert_eq!(new["exact"].cwd.as_deref(), Some("/work/project"));
        assert_eq!(new["exact"].agent_nickname.as_deref(), Some("Worker A"));
        assert_eq!(new["exact"].agent_role.as_deref(), Some("Backend"));
        assert_eq!(new["exact"].agent_path.as_deref(), Some("root/a"));
        assert_eq!(new["exact"].model_provider.as_deref(), Some("local"));
        assert_eq!(new["exact"].updated_at_ms, Some(2000));
        assert!(new["prompt-title"].title.is_none());
        assert_eq!(
            new["prompt-title"].name.as_deref(),
            Some("Custom session name")
        );
        assert_eq!(scratch.snapshot(), before);
    }

    #[test]
    fn suppresses_missing_optional_fields_and_oversized_values() {
        let scratch = Scratch::new();
        let path = scratch.0.join("optional.sqlite");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE threads (
                    id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, name TEXT,
                    updated_at_ms TEXT
                )",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO threads VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    "large",
                    "/rollouts/large.jsonl",
                    "ordinary title",
                    "x".repeat(MAX_FIELD_BYTES + 1),
                    "not-a-timestamp"
                ],
            )
            .unwrap();
        drop(connection);

        let result = read_codex_thread_metadata(&path, &["large".to_owned()].into()).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result["large"].title, None);
        assert_eq!(result["large"].name, None);
        assert_eq!(result["large"].cwd, None);
        assert_eq!(result["large"].updated_at_ms, None);
    }

    #[test]
    fn rejects_unsupported_thread_schemas_and_excessive_columns() {
        let scratch = Scratch::new();
        for (name, schema) in [
            (
                "no-rollout.sqlite",
                "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT)",
            ),
            (
                "unindexed.sqlite",
                "CREATE TABLE threads (id TEXT, rollout_path TEXT)",
            ),
            (
                "view.sqlite",
                "CREATE VIEW threads AS SELECT 'id' AS id, 'path' AS rollout_path",
            ),
        ] {
            let path = scratch.0.join(name);
            Connection::open(&path)
                .unwrap()
                .execute_batch(schema)
                .unwrap();
            assert!(
                read_codex_thread_metadata(&path, &["requested".to_owned()].into())
                    .unwrap()
                    .is_empty(),
                "accepted unsupported schema {name}"
            );
        }

        let path = scratch.0.join("too-many-columns.sqlite");
        let columns = (0..MAX_COLUMNS)
            .map(|index| format!(", extra_{index} TEXT"))
            .collect::<String>();
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT{columns})"
            ))
            .unwrap();
        assert!(
            read_codex_thread_metadata(&path, &["requested".to_owned()].into())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn refuses_more_than_the_requested_thread_limit() {
        let scratch = Scratch::new();
        let path = scratch.0.join("threads.sqlite");
        let _db = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "",
        );
        let sessions = (0..=MAX_THREADS)
            .map(|index| format!("session-{index}"))
            .collect();
        assert!(read_codex_thread_metadata(&path, &sessions).is_err());
    }

    #[test]
    fn read_only_reads_do_not_create_sidecars_or_change_directory_entries() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let db = create_threads(
            &path,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, first_user_message TEXT
            )",
            "INSERT INTO threads VALUES
                ('requested', '/rollouts/requested.jsonl', 'Title', 'not the title')",
        );
        drop(db);
        fs::set_permissions(&path, Permissions::from_mode(0o444)).unwrap();

        let before = scratch.snapshot();
        let result = read_codex_thread_metadata(&path, &["requested".to_owned()].into()).unwrap();
        assert_eq!(result["requested"].title.as_deref(), Some("Title"));
        assert_eq!(scratch.snapshot(), before);
        assert_eq!(before.len(), 1, "fixture should start without sidecars");

        assert!(read_codex_thread_metadata(&scratch.0, &BTreeSet::new()).is_err());
        assert_eq!(scratch.snapshot(), before);
    }

    #[test]
    fn refuses_linked_database_paths_without_touching_the_target() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new();
        let target = scratch.0.join("state_5.sqlite");
        let db = create_threads(
            &target,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        drop(db);
        let linked = scratch.0.join("linked.sqlite");
        symlink(&target, &linked).unwrap();

        let before = scratch.snapshot();
        assert!(read_codex_thread_metadata(&linked, &["requested".to_owned()].into()).is_err());
        assert_eq!(scratch.snapshot(), before);
    }

    #[test]
    fn a_busy_database_fails_promptly_without_mutating_its_files() {
        let scratch = Scratch::new();
        let path = scratch.0.join("busy.sqlite");
        let writer = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let before = scratch.snapshot();
        let started = Instant::now();
        let result = read_codex_thread_metadata(&path, &["requested".to_owned()].into());
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(scratch.snapshot(), before);
        writer.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn selected_codex_metadata_reads_current_wal_without_writing_native_files() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state #5?metadata.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT,
                   name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT, agent_path TEXT,
                   model_provider TEXT, updated_at_ms INTEGER, first_user_message TEXT);
                 INSERT INTO threads VALUES ('exact', '/native/sessions/known.jsonl', 'native title',
                   NULL, '/work/project', 'Worker A', 'Backend', 'root/a', 'local', 1000, 'private body');
                 INSERT INTO threads VALUES ('unlinked', '/other/session.jsonl', 'Unlinked Title',
                   NULL, NULL, NULL, NULL, NULL, NULL, 1000, 'other body');
                 UPDATE threads SET name='Renamed session', updated_at_ms=2000 WHERE id='exact';
                 INSERT INTO threads VALUES ('raw-title', '/native/sessions/raw-title.jsonl',
                   'A private initial query', NULL, NULL, NULL, NULL, NULL, NULL, 1000,
                   'A private initial query with more text');",
            )
            .unwrap();
        // A current native read mark is available in the existing SHM.
        let reader = writer.unchecked_transaction().unwrap();
        let _: String = reader
            .query_row("SELECT name FROM threads WHERE id='exact'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let before = scratch.snapshot();
        assert!(
            before.contains_key(&OsString::from("state #5?metadata.sqlite-wal"))
                && before.contains_key(&OsString::from("state #5?metadata.sqlite-shm")),
            "fixture must have an active WAL and shared-memory file"
        );

        let projected =
            read_codex_thread_metadata(&path, &["exact".to_owned(), "raw-title".to_owned()].into())
                .unwrap();
        assert_eq!(projected.len(), 2);
        assert!(projected["raw-title"].title.is_none());
        let row = &projected["exact"];
        assert_eq!(row.name.as_deref(), Some("Renamed session"));
        assert_eq!(row.agent_role.as_deref(), Some("Backend"));
        assert_eq!(row.updated_at_ms, Some(2000));
        assert_eq!(scratch.snapshot(), before);
        assert!(
            reader
                .query_row("SELECT count(*) FROM threads", [], |row| row
                    .get::<_, i64>(0))
                .is_ok()
        );
    }

    fn snapshot_dir(root: &Path) -> BTreeMap<OsString, Vec<u8>> {
        fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_owned(),
                    fs::read(path).unwrap(),
                )
            })
            .collect()
    }

    fn requested(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn entry_names(root: &Path) -> BTreeSet<OsString> {
        fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect()
    }

    fn companion(path: &Path, suffix: &str) -> PathBuf {
        let mut raw = path.as_os_str().to_os_string();
        raw.push(suffix);
        PathBuf::from(raw)
    }

    #[test]
    fn state_snapshot_reads_old_and_new_schemas_and_revalidates() {
        let scratch = Scratch::new();
        let old_dir = scratch.0.join("old home");
        fs::create_dir(&old_dir).unwrap();
        let old_path = old_dir.join("state_5.sqlite");
        let old = create_threads(
            &old_path,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT,
                first_user_message TEXT, cwd TEXT, updated_at INTEGER
            )",
            "INSERT INTO threads VALUES
                ('old', '/rollouts/old.jsonl', 'Old title', 'different prompt',
                 '/work/old', 1234),
                ('other', '/rollouts/other.jsonl', 'Other', 'other prompt', '/other', 9)",
        );
        drop(old);
        let before = snapshot_dir(&old_dir);
        let snapshot =
            read_codex_state_snapshot(&old_path, &requested(&["old"])).expect("old snapshot");
        let old = &snapshot.metadata()["old"];
        assert_eq!(old.title.as_deref(), Some("Old title"));
        assert_eq!(old.cwd.as_deref(), Some("/work/old"));
        assert_eq!(old.updated_at_ms, Some(1_234_000));
        assert_eq!(snapshot.metadata().len(), 1);
        assert!(snapshot.revalidate());
        assert_eq!(snapshot_dir(&old_dir), before);

        let new_dir = scratch.0.join("new home #5?fixture");
        fs::create_dir(&new_dir).unwrap();
        let new_path = new_dir.join("state_5.sqlite");
        let new = create_threads(
            &new_path,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, name TEXT, cwd TEXT,
                agent_nickname TEXT, agent_role TEXT, agent_path TEXT, model_provider TEXT,
                updated_at_ms INTEGER, first_user_message TEXT
            )",
            "INSERT INTO threads VALUES
                ('exact', '/rollouts/exact.jsonl', 'Prompt?', 'Explicit name',
                 '/work/project', 'Worker A', 'Backend', 'root/a', 'local', 2000,
                 'Prompt?'),
                ('raw', '/rollouts/raw.jsonl', 'Raw title', NULL, NULL, NULL, NULL,
                 NULL, NULL, 1000, 'Raw title')",
        );
        drop(new);
        let before = snapshot_dir(&new_dir);
        let (proof, metadata) = read_codex_state_snapshot(&new_path, &requested(&["exact", "raw"]))
            .expect("new snapshot")
            .into_parts();
        assert_eq!(metadata.len(), 2);
        assert!(metadata["exact"].title.is_none());
        assert_eq!(metadata["exact"].name.as_deref(), Some("Explicit name"));
        assert_eq!(metadata["exact"].updated_at_ms, Some(2000));
        assert!(metadata["raw"].title.is_none());
        assert!(proof.revalidate());
        assert_eq!(snapshot_dir(&new_dir), before);
    }

    #[test]
    fn state_snapshot_degrades_safely_for_missing_empty_malformed_and_unsupported_state() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let ids = requested(&["requested"]);
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);

        fs::write(&path, b"").unwrap();
        let before = snapshot_dir(&scratch.0);
        let empty = read_codex_state_snapshot(&path, &ids);
        assert!(
            empty
                .as_ref()
                .is_none_or(|snapshot| snapshot.metadata().is_empty())
        );
        assert_eq!(snapshot_dir(&scratch.0), before);

        fs::write(&path, b"not a sqlite database").unwrap();
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);

        fs::remove_file(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE VIEW threads AS SELECT 'requested' AS id, '/rollouts/x' AS rollout_path",
            )
            .unwrap();
        drop(connection);
        let before = snapshot_dir(&scratch.0);
        let snapshot = read_codex_state_snapshot(&path, &ids).expect("unsupported schema proof");
        assert!(snapshot.metadata().is_empty());
        assert!(snapshot.revalidate());
        assert_eq!(snapshot_dir(&scratch.0), before);
    }

    #[test]
    fn state_snapshot_reads_live_wal_and_revalidates_without_writing_files() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT,
                   name TEXT, first_user_message TEXT, updated_at_ms INTEGER);
                 INSERT INTO threads VALUES ('exact', '/rollouts/exact.jsonl',
                   'Native title', NULL, 'private body', 1000);",
            )
            .unwrap();
        let reader = writer.unchecked_transaction().unwrap();
        let _: String = reader
            .query_row("SELECT title FROM threads WHERE id='exact'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let before = snapshot_dir(&scratch.0);
        assert!(
            before.contains_key(&OsString::from("state_5.sqlite-wal"))
                && before.contains_key(&OsString::from("state_5.sqlite-shm"))
        );
        let snapshot =
            read_codex_state_snapshot(&path, &requested(&["exact"])).expect("WAL snapshot");
        assert_eq!(
            snapshot.metadata()["exact"].title.as_deref(),
            Some("Native title")
        );
        assert_eq!(snapshot_dir(&scratch.0), before);
        let before_revalidation = snapshot_dir(&scratch.0);
        assert!(snapshot.revalidate());
        assert_eq!(snapshot_dir(&scratch.0), before_revalidation);
        drop(reader);

        // Advancing the same WAL file keeps the database epoch and remains
        // valid at delivery within the documented semantics.
        writer
            .execute(
                "UPDATE threads SET name='Advanced name' WHERE id='exact'",
                [],
            )
            .unwrap();
        let before_advance_revalidation = snapshot_dir(&scratch.0);
        assert!(snapshot.revalidate());
        assert_eq!(snapshot_dir(&scratch.0), before_advance_revalidation);
        let reader = writer.unchecked_transaction().unwrap();
        let _: i64 = reader
            .query_row(
                "SELECT count(*) FROM threads WHERE id='exact' AND name='Advanced name'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let advanced =
            read_codex_state_snapshot(&path, &requested(&["exact"])).expect("advanced snapshot");
        assert_eq!(
            advanced.metadata()["exact"].name.as_deref(),
            Some("Advanced name")
        );
        assert!(advanced.revalidate());
        drop(reader);
    }

    #[test]
    fn state_revalidation_rejects_mutated_missing_and_same_id_replaced_databases() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let database = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl', 'Title')",
        );
        drop(database);
        let snapshot =
            read_codex_state_snapshot(&path, &requested(&["requested"])).expect("snapshot");
        assert!(snapshot.revalidate());

        let mutator = Connection::open(&path).unwrap();
        mutator
            .execute(
                "UPDATE threads SET title='Mutated database title' WHERE id='requested'",
                [],
            )
            .unwrap();
        drop(mutator);
        assert!(!snapshot.revalidate());

        let replacement = scratch.0.join("replacement.sqlite");
        let database = create_threads(
            &replacement,
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, first_user_message TEXT
            )",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl',
                'Replacement', 'different prompt')",
        );
        drop(database);
        fs::rename(&replacement, &path).unwrap();
        assert!(!snapshot.revalidate());
        let fresh =
            read_codex_state_snapshot(&path, &requested(&["requested"])).expect("fresh snapshot");
        assert_eq!(
            fresh.metadata()["requested"].title.as_deref(),
            Some("Replacement")
        );
        assert!(fresh.revalidate());

        fs::remove_file(&path).unwrap();
        assert!(!fresh.revalidate());
    }

    #[test]
    fn state_revalidation_rejects_unsafe_replaced_and_oversized_companions() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let database = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        drop(database);
        let snapshot =
            read_codex_state_snapshot(&path, &requested(&["requested"])).expect("snapshot");
        assert!(snapshot.revalidate());

        let target = scratch.0.join("companion-target");
        fs::write(&target, b"").unwrap();
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = companion(&path, suffix);
            symlink(&target, &sidecar).unwrap();
            assert!(!snapshot.revalidate(), "accepted symlink {suffix}");
            fs::remove_file(&sidecar).unwrap();
            assert!(snapshot.revalidate());

            fs::hard_link(&target, &sidecar).unwrap();
            assert!(!snapshot.revalidate(), "accepted hardlink {suffix}");
            fs::remove_file(&sidecar).unwrap();
            assert!(snapshot.revalidate());

            let file = fs::File::create(&sidecar).unwrap();
            file.set_len(MAX_CODEX_STATE_COMPANION_BYTES + 1).unwrap();
            drop(file);
            assert!(!snapshot.revalidate(), "accepted oversized {suffix}");
            fs::remove_file(&sidecar).unwrap();
            assert!(snapshot.revalidate());

            fs::create_dir(&sidecar).unwrap();
            assert!(!snapshot.revalidate(), "accepted directory {suffix}");
            fs::remove_dir(&sidecar).unwrap();
            assert!(snapshot.revalidate());
        }
        fs::write(companion(&path, "-journal"), b"hot journal").unwrap();
        assert!(!snapshot.revalidate());
        fs::remove_file(companion(&path, "-journal")).unwrap();
        fs::write(companion(&path, "-journal"), b"").unwrap();
        assert!(snapshot.revalidate());
        fs::remove_file(companion(&path, "-journal")).unwrap();
        assert!(snapshot.revalidate());

        // A new safe WAL on the same unchanged database is an acceptable epoch
        // companion; replacing an existing WAL inode is rejected.
        fs::write(companion(&path, "-wal"), b"").unwrap();
        assert!(snapshot.revalidate());
        fs::remove_file(companion(&path, "-wal")).unwrap();
        fs::remove_file(&target).unwrap();
    }

    #[test]
    fn state_revalidation_rejects_replaced_wal_file() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                 CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT);
                 INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl', 'Title');",
            )
            .unwrap();
        let snapshot =
            read_codex_state_snapshot(&path, &requested(&["requested"])).expect("WAL snapshot");
        assert!(snapshot.revalidate());
        let wal = companion(&path, "-wal");
        assert!(wal.is_file());
        fs::remove_file(&wal).unwrap();
        fs::write(&wal, b"").unwrap();
        assert!(!snapshot.revalidate(), "replaced WAL inode was accepted");
    }

    #[test]
    fn state_snapshot_rejects_unsafe_paths_and_members_without_mutating_directory() {
        let scratch = Scratch::new();
        let ids = requested(&["requested"]);
        let wrong = scratch.0.join("other.sqlite");
        let database = create_threads(
            &wrong,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        drop(database);
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&wrong, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);
        assert!(read_codex_state_snapshot(Path::new("state_5.sqlite"), &ids).is_none());

        let target = scratch.0.join("target.sqlite");
        fs::rename(&wrong, &target).unwrap();
        let path = scratch.0.join("state_5.sqlite");
        symlink(&target, &path).unwrap();
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);
        fs::remove_file(&path).unwrap();

        fs::hard_link(&target, &path).unwrap();
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);
        fs::remove_file(&path).unwrap();
        fs::remove_file(&target).unwrap();

        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_CODEX_STATE_DATABASE_BYTES + 1).unwrap();
        drop(file);
        let before = entry_names(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(entry_names(&scratch.0), before);
        fs::remove_file(&path).unwrap();

        let database = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        drop(database);
        let external = scratch.0.join("external-sidecar");
        fs::write(&external, b"").unwrap();
        symlink(&external, companion(&path, "-wal")).unwrap();
        let before = snapshot_dir(&scratch.0);
        assert!(read_codex_state_snapshot(&path, &ids).is_none());
        assert_eq!(snapshot_dir(&scratch.0), before);
    }

    #[test]
    fn busy_state_snapshot_returns_none_promptly_without_mutation() {
        let scratch = Scratch::new();
        let path = scratch.0.join("state_5.sqlite");
        let writer = create_threads(
            &path,
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT)",
            "INSERT INTO threads VALUES ('requested', '/rollouts/requested.jsonl')",
        );
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let before = snapshot_dir(&scratch.0);
        let started = Instant::now();
        assert!(read_codex_state_snapshot(&path, &requested(&["requested"])).is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(snapshot_dir(&scratch.0), before);
        writer.execute_batch("ROLLBACK").unwrap();
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod unix_tests {
    use super::*;
    use std::fs::{self, FileTimes};
    use std::io::{Read, Write};
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let index = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agenturm file identity 测试 {}-{nonce}-{index}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            // On Darwin the system temp directory arrives through /var, which
            // is a symlink to /private/var. Resolve the trusted root once, as
            // configured source roots are resolved, then exercise the real
            // system temp tree with spaces and Unicode below it.
            let path = path.canonicalize().unwrap();
            Self(path)
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn running_as_root() -> bool {
        Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|uid| uid.trim().parse::<u32>().ok())
            == Some(0)
    }

    #[test]
    fn opens_canonical_system_temp_paths_with_spaces_and_unicode() {
        let scratch = Scratch::new();
        assert!(scratch.0.is_absolute());
        let nested = scratch
            .0
            .join("folder with spaces")
            .join("unicodé-测试-目录");
        fs::create_dir_all(&nested).unwrap();
        let path = nested.join("session data ü.jsonl");
        let bytes = b"{\"type\":\"session\"}\n";
        fs::write(&path, bytes).unwrap();

        let mut opened = RegularFile::open_no_follow(&path).unwrap();
        let identity = opened.identity();
        assert_eq!(identity.length(), bytes.len() as u64);
        assert!(identity.matches(opened.file()));
        assert!(opened.is_unchanged());
        let mut read = String::new();
        opened.file_mut().read_to_string(&mut read).unwrap();
        assert_eq!(read.as_bytes(), bytes);

        let fresh = RegularFile::open_no_follow(&path).unwrap();
        assert_eq!(fresh.identity(), identity);
        assert!(identity.matches(fresh.file()));

        assert!(RegularFile::open_no_follow(Path::new("relative.jsonl")).is_err());
        assert!(RegularFile::open_no_follow(Path::new("/tmp/../etc/passwd")).is_err());
        assert!(RegularFile::open_no_follow(Path::new("/")).is_err());
    }

    #[test]
    fn refuses_symlinked_descendants() {
        let scratch = Scratch::new();
        let real_directory = scratch.join("real directory");
        fs::create_dir(&real_directory).unwrap();
        let member = real_directory.join("member.jsonl");
        fs::write(&member, b"member\n").unwrap();

        let linked_directory = scratch.join("linked directory");
        symlink(&real_directory, &linked_directory).unwrap();
        assert!(RegularFile::open_no_follow(&linked_directory.join("member.jsonl")).is_err());

        let linked_file = scratch.join("linked file.jsonl");
        symlink(&member, &linked_file).unwrap();
        assert!(RegularFile::open_no_follow(&linked_file).is_err());

        // The same member without any symlinked component is accepted.
        RegularFile::open_no_follow(&member).unwrap();
    }

    #[test]
    fn refuses_fifo_without_blocking() {
        let scratch = Scratch::new();
        let fifo = scratch.join("member.fifo");
        let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(status.success());

        let started = Instant::now();
        assert!(RegularFile::open_no_follow(&fifo).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn refuses_multiply_linked_files() {
        let scratch = Scratch::new();
        let path = scratch.join("member.jsonl");
        fs::write(&path, b"member\n").unwrap();
        fs::hard_link(&path, scratch.join("other.jsonl")).unwrap();
        assert!(RegularFile::open_no_follow(&path).is_err());
    }

    #[test]
    fn refuses_a_replaced_path_against_the_opened_identity() {
        let scratch = Scratch::new();
        let path = scratch.join("member.jsonl");
        fs::write(&path, b"original\n").unwrap();
        let mut opened = RegularFile::open_no_follow(&path).unwrap();
        let identity = opened.identity();

        let replacement = scratch.join("replacement.jsonl");
        fs::write(&replacement, b"original\n").unwrap();
        fs::rename(&replacement, &path).unwrap();

        // The existing descriptor still names the original file, whose link
        // count and change time moved on replacement; a fresh
        // descriptor-relative open must present a different identity.
        assert!(!opened.is_unchanged());
        let mut bytes = String::new();
        opened.file_mut().read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "original\n");

        let fresh = RegularFile::open_no_follow(&path).unwrap();
        assert_ne!(fresh.identity(), identity);
        assert!(!identity.matches(fresh.file()));
        assert_eq!(fresh.identity().inode(), fs::metadata(&path).unwrap().ino());
    }

    #[test]
    fn refuses_denied_reads_without_treating_them_as_valid() {
        if running_as_root() {
            return;
        }
        let scratch = Scratch::new();
        let path = scratch.join("member.jsonl");
        fs::write(&path, b"member\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let error = match RegularFile::open_no_follow(&path) {
            Ok(_) => panic!("denied member opened"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let denied_directory = scratch.join("denied directory");
        fs::create_dir(&denied_directory).unwrap();
        let nested = denied_directory.join("member.jsonl");
        fs::write(&nested, b"member\n").unwrap();
        fs::set_permissions(&denied_directory, fs::Permissions::from_mode(0o000)).unwrap();
        let error = match RegularFile::open_no_follow(&nested) {
            Ok(_) => panic!("member below denied directory opened"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        fs::set_permissions(&denied_directory, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn same_length_rewrite_changes_the_mutation_stamp_before_delivery() {
        let scratch = Scratch::new();
        let path = scratch.join("member.jsonl");
        fs::write(&path, b"aaaa\n").unwrap();
        let opened = RegularFile::open_no_follow(&path).unwrap();
        let before = opened.identity();
        assert!(opened.is_unchanged());

        // Same device, inode and length; force a distinct modification stamp
        // so coarse filesystem timestamp granularity cannot mask the rewrite.
        let mut writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
        writer.write_all(b"bbbb\n").unwrap();
        writer
            .set_times(
                FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_600_000_000)),
            )
            .unwrap();
        assert_eq!(before.length(), opened.identity().length());
        assert!(!opened.is_unchanged());

        let fresh = RegularFile::open_no_follow(&path).unwrap();
        assert_eq!(fresh.identity().length(), before.length());
        assert_ne!(fresh.identity(), before);
        assert!(!before.matches(fresh.file()));
    }

    #[test]
    fn snapshot_guard_is_callable_without_the_codex_sql_reader() {
        let scratch = Scratch::new();
        let db = scratch.join("history.sqlite");
        let store = crate::Store::open_collector(&db).unwrap();
        let page = store
            .query_sessions(&crate::SessionQuery::latest(4))
            .unwrap();
        let snapshot = page.snapshot_id;
        store.verify_native_context_snapshot(snapshot).unwrap();

        let future =
            agenturm_kernel::ReadSnapshot::new(snapshot.watermark() + 1, snapshot.incarnation());
        assert!(store.verify_native_context_snapshot(future).is_err());

        let reader = crate::Store::open_read_only(&db).unwrap();
        reader.verify_native_context_snapshot(snapshot).unwrap();
    }
}
