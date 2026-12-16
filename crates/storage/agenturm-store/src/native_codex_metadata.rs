//! Read-only selected Codex metadata and shared Unix file-identity checks.
//!
//! The Codex SQL reader remains Linux-only until D-008 qualifies it on Darwin.
//! The generic snapshot guard and descriptor-relative regular-file primitives
//! are available on both Linux and macOS for prompt and roster readers.

#[cfg(target_os = "linux")]
use rusqlite::{Connection, OpenFlags, OptionalExtension};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use rustix::fs::{Mode, OFlags, open, openat};
#[cfg(target_os = "linux")]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs::{File, Metadata};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::fs::MetadataExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::{Component, Path};

#[cfg(target_os = "linux")]
const MAX_FIELD_BYTES: usize = 4096;
#[cfg(target_os = "linux")]
const MAX_THREADS: usize = 256;
#[cfg(target_os = "linux")]
const MAX_COLUMNS: usize = 128;

#[cfg(target_os = "linux")]
#[derive(Default)]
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
#[cfg(target_os = "linux")]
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn selected_codex_metadata_reads_current_wal_without_writing_native_files() {
        let prefix = std::env::temp_dir().join(format!(
            "agenturm-codex-native-context-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&prefix).unwrap();
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                fs::remove_dir_all(&self.0).unwrap();
            }
        }
        let scratch = Scratch(prefix);
        let path = scratch.0.join("state #5.sqlite");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT,
               name TEXT, cwd TEXT, agent_nickname TEXT, agent_role TEXT, agent_path TEXT,
               model_provider TEXT, updated_at_ms INTEGER, first_user_message TEXT);
             INSERT INTO threads VALUES ('exact', '/native/sessions/known.jsonl', 'native title',
               NULL, '/work/project', 'Worker A', 'Backend', 'root/a', 'local', 1000, 'private body');
             INSERT INTO threads VALUES ('unlinked', '/other/session.jsonl', 'Unlinked title',
               NULL, NULL, NULL, NULL, NULL, NULL, 1000, 'other body');
             UPDATE threads SET name='Renamed session', updated_at_ms=2000 WHERE id='exact';
             INSERT INTO threads VALUES ('raw-title', '/native/sessions/raw-title.jsonl',
               'A private initial query', NULL, NULL, NULL, NULL, NULL, NULL, 1000,
               'A private initial query with more text');"
        ).unwrap();
        // A current native read mark is available in the existing SHM.
        let reader = writer.unchecked_transaction().unwrap();
        let _: String = reader
            .query_row("SELECT name FROM threads WHERE id='exact'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let paths = [
            path.clone(),
            scratch.0.join("state #5.sqlite-wal"),
            scratch.0.join("state #5.sqlite-shm"),
        ];
        let bytes = || paths.each_ref().map(|path| fs::read(path).unwrap());
        let original = bytes();
        let projected =
            read_codex_thread_metadata(&path, &["exact".to_owned(), "raw-title".to_owned()].into())
                .unwrap();
        assert_eq!(projected.len(), 2);
        assert!(projected["raw-title"].title.is_none());
        let row = &projected["exact"];
        assert_eq!(row.name.as_deref(), Some("Renamed session"));
        assert_eq!(row.agent_role.as_deref(), Some("Backend"));
        assert_eq!(row.updated_at_ms, Some(2000));
        assert!(
            bytes() == original,
            "native SQLite files changed while checking metadata"
        );
        assert!(
            reader
                .query_row("SELECT count(*) FROM threads", [], |row| row
                    .get::<_, i64>(0))
                .is_ok()
        );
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
