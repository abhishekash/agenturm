#![cfg(any(target_os = "linux", target_os = "macos"))]

use agenturm_storage_lease::WriterLease;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tick = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-storage-lease-{}-{tick}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let db = root.join("fixture.db");
        fs::write(&db, b"unchanged scratch bytes").unwrap();
        Self { root, db }
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(".fixture.db.agenturm-writer.lock")
    }

    fn assert_unchanged(&self) {
        assert_eq!(fs::read(&self.db).unwrap(), b"unchanged scratch bytes");
        assert!(!self.root.join("fixture.db-wal").exists());
        assert!(!self.root.join("fixture.db-shm").exists());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const PROBE_ENV: &str = "AGENTURM_STORAGE_LEASE_PROBE";

fn probe_command(db: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm-storage-lease-probe"));
    command.arg(db).env(PROBE_ENV, "1");
    command
}

fn start_holder(db: &Path) -> Child {
    let mut child = probe_command(db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n", "probe did not acquire lease");
    child
}

fn stop_holder(mut child: Child) {
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

fn assert_probe_denied(db: &Path) {
    let output = probe_command(db)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(3),
        "competing probe unexpectedly acquired or failed differently: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("ready"));
}

fn acquire_after_release(db: &Path) -> WriterLease {
    // A concurrent test can fork while this process holds a lock FD. The
    // child's inherited FD closes on exec, but a nonblocking reacquire in the
    // parent may briefly see WouldBlock before that exec completes.
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match WriterLease::acquire(db) {
            Ok(lease) => return lease,
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("released writer lock stayed unavailable: {error}"),
        }
    }
}

fn assert_contended(db: &Path) {
    let error = WriterLease::acquire(db)
        .err()
        .expect("competing writer acquired a held lease");
    assert_eq!(
        error.kind(),
        ErrorKind::WouldBlock,
        "unexpected contention error: {error}"
    );
    assert!(
        error
            .to_string()
            .contains("already held by another process"),
        "contention error should identify the held lease: {error}"
    );
}

#[test]
fn two_child_processes_contend_and_reader_alongside_writer() {
    let fixture = Fixture::new();
    let holder = start_holder(&fixture.db);

    // A second independent process is denied while the holder retains the lease.
    assert_probe_denied(&fixture.db);
    assert_contended(&fixture.db);

    // A plain reader still opens and reads the database alongside the writer.
    let mut reader = File::open(&fixture.db).unwrap();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"unchanged scratch bytes");
    drop(reader);
    fixture.assert_unchanged();

    stop_holder(holder);
    // Both a fresh child process and this process can acquire after exit.
    let next = start_holder(&fixture.db);
    assert_contended(&fixture.db);
    stop_holder(next);
    let lease = acquire_after_release(&fixture.db);
    lease.verify_admission().unwrap();
    fixture.assert_unchanged();
}

#[test]
fn second_process_and_symlink_alias_contend_without_db_mutation() {
    let fixture = Fixture::new();
    let alias = fixture.root.join("alias.db");
    symlink(&fixture.db, &alias).unwrap();
    let dir_alias = fixture.root.join("alias-dir");
    symlink(&fixture.root, &dir_alias).unwrap();
    let via_dir = dir_alias.join("fixture.db");
    let child = start_holder(&fixture.db);
    assert_contended(&fixture.db);
    assert_contended(&alias);
    assert_contended(&via_dir);
    fixture.assert_unchanged();
    stop_holder(child);
    let lease = WriterLease::acquire(&alias).unwrap();
    lease.verify_admission().unwrap();
    fixture.assert_unchanged();
}

#[test]
fn same_process_acquisitions_share_lock_until_final_drop() {
    let fixture = Fixture::new();
    let alias = fixture.root.join("alias.db");
    symlink(&fixture.db, &alias).unwrap();
    let first = WriterLease::acquire(&fixture.db).unwrap();
    let second = WriterLease::acquire(&alias).unwrap();
    assert_eq!(first.database_path(), second.database_path());
    assert_eq!(first.lock_path(), second.lock_path());
    first.verify_admission().unwrap();
    second.verify_admission().unwrap();
    drop(first);
    assert_probe_denied(&fixture.db);
    drop(second);
    stop_holder(start_holder(&fixture.db));
    fixture.assert_unchanged();
}

#[test]
fn killed_owner_releases_os_lock() {
    let fixture = Fixture::new();
    let mut child = start_holder(&fixture.db);
    let lock_path = fixture.lock_path();
    let initial = fs::symlink_metadata(&lock_path).unwrap();
    assert!(initial.is_file());
    assert_eq!(initial.mode() & 0o7777, 0o600);
    assert_eq!(initial.nlink(), 1);
    let database = fs::symlink_metadata(&fixture.db).unwrap();
    assert_eq!(initial.uid(), database.uid());

    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let lease = WriterLease::acquire(&fixture.db).unwrap();
    lease.verify_admission().unwrap();
    let reused = fs::symlink_metadata(&lock_path).unwrap();
    assert_eq!(
        (reused.dev(), reused.ino()),
        (initial.dev(), initial.ino()),
        "reacquisition should reuse the existing private lock file"
    );
    assert_eq!(reused.uid(), initial.uid());
    fixture.assert_unchanged();
}

#[test]
fn lock_symlink_or_replacement_is_rejected() {
    let fixture = Fixture::new();
    let lock_path = fixture.lock_path();
    let other = fixture.root.join("other");
    fs::write(&other, b"other").unwrap();
    symlink(&other, &lock_path).unwrap();
    assert!(WriterLease::acquire(&fixture.db).is_err());
    fs::remove_file(&lock_path).unwrap();
    fs::create_dir(&lock_path).unwrap();
    assert!(WriterLease::acquire(&fixture.db).is_err());
    fs::remove_dir(&lock_path).unwrap();
    let lease = WriterLease::acquire(&fixture.db).unwrap();
    lease.verify_admission().unwrap();
    fs::rename(&lock_path, fixture.root.join("held.lock")).unwrap();
    assert!(lease.verify_admission().is_err());
    File::create(&lock_path).unwrap();
    assert!(lease.verify_admission().is_err());
    fixture.assert_unchanged();
}

#[test]
fn hardlink_alias_cannot_select_another_process_lock() {
    let fixture = Fixture::new();
    let alias = fixture.root.join("hardlink.db");
    let child = start_holder(&fixture.db);
    fs::hard_link(&fixture.db, &alias).unwrap();
    // The child already holds the original lock. A second process must not
    // derive a different sibling lock from this alias to the same inode.
    assert!(WriterLease::acquire(&alias).is_err());
    assert_probe_denied(&alias);
    stop_holder(child);
    assert!(WriterLease::acquire(&fixture.db).is_err());
    fs::remove_file(&alias).unwrap();

    let lease = WriterLease::acquire(&fixture.db).unwrap();
    fs::hard_link(&fixture.db, &alias).unwrap();
    assert!(lease.verify_admission().is_err());
    fs::remove_file(&alias).unwrap();
    lease.verify_admission().unwrap();
    fixture.assert_unchanged();
}

#[test]
fn symlink_retarget_and_atomic_db_replacement_are_rejected() {
    let fixture = Fixture::new();
    let alias = fixture.root.join("alias.db");
    let alternate = fixture.root.join("alternate.db");
    fs::write(&alternate, b"another scratch file").unwrap();
    symlink(&fixture.db, &alias).unwrap();
    let lease = WriterLease::acquire(&alias).unwrap();
    lease.verify_admission().unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&alternate, &alias).unwrap();
    assert!(lease.verify_admission().is_err());
    drop(lease);
    let direct = acquire_after_release(&fixture.db);
    fs::rename(&fixture.db, fixture.root.join("held.db")).unwrap();
    fs::write(&fixture.db, b"unchanged scratch bytes").unwrap();
    assert!(direct.verify_admission().is_err());
    // This experiment checks identity, never performs a database write.
    fixture.assert_unchanged();
}

#[test]
fn replacement_owner_mismatch_denies_and_reacquisition_rebinds() {
    let fixture = Fixture::new();
    let lock_path = fixture.lock_path();
    let first = WriterLease::acquire(&fixture.db).unwrap();
    first.verify_admission().unwrap();
    let initial_lock = fs::symlink_metadata(&lock_path).unwrap();

    let moved = fixture.root.join("held.db");
    fs::rename(&fixture.db, &moved).unwrap();
    fs::write(&fixture.db, b"replacement scratch bytes").unwrap();

    // The active lease notices its bound path changed. A new acquisition
    // under the still-held lock path cannot silently rebind to another inode.
    assert!(first.verify_admission().is_err());
    let error = WriterLease::acquire(&fixture.db)
        .err()
        .expect("replaced target must not share the active owner");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
    assert!(error.to_string().contains("active owner"), "{error}");
    // An independent process also cannot take the lock while the old owner
    // still retains its descriptor.
    assert_probe_denied(&fixture.db);

    drop(first);
    let second = acquire_after_release(&fixture.db);
    second.verify_admission().unwrap();
    let rebound_lock = fs::symlink_metadata(&lock_path).unwrap();
    assert_eq!(
        (rebound_lock.dev(), rebound_lock.ino()),
        (initial_lock.dev(), initial_lock.ino())
    );
    assert_eq!(fs::read(&fixture.db).unwrap(), b"replacement scratch bytes");
    assert_eq!(fs::read(&moved).unwrap(), b"unchanged scratch bytes");
    drop(second);

    // The renamed original path can bind its own owner after the old lease
    // is released, without reading or rewriting any history data.
    let moved_lease = acquire_after_release(&moved);
    moved_lease.verify_admission().unwrap();
    assert_eq!(fs::read(&moved).unwrap(), b"unchanged scratch bytes");
}

#[test]
fn nonprivate_lock_mode_is_rejected() {
    let fixture = Fixture::new();
    let lock_path = fixture.lock_path();
    fs::write(&lock_path, b"lock").unwrap();
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(WriterLease::acquire(&fixture.db).is_err());

    // A valid private lock file is owner-checked again on later admissions.
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
    let lease = WriterLease::acquire(&fixture.db).unwrap();
    lease.verify_admission().unwrap();
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(lease.verify_admission().is_err());
    fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600)).unwrap();
    lease.verify_admission().unwrap();

    let extra_link = fixture.root.join("lock-link");
    fs::hard_link(&lock_path, &extra_link).unwrap();
    assert!(lease.verify_admission().is_err());
    fs::remove_file(&extra_link).unwrap();
    lease.verify_admission().unwrap();
    fixture.assert_unchanged();
}

#[test]
fn relative_database_path_is_rejected() {
    let error = WriterLease::acquire(Path::new("fixture.db"))
        .err()
        .expect("relative path must not acquire a lease");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
    assert!(error.to_string().contains("absolute"), "{error}");
}
