#![cfg(any(target_os = "linux", target_os = "macos"))]

#[cfg(target_os = "macos")]
use agenturm_kernel::ExtensionId;
#[cfg(target_os = "macos")]
use agenturm_storage_service::{
    AdminFailure, GrantBinding, NativeClientError, NativeStore, ReaderHistoryReply,
    ReaderHistoryRequest,
};
#[cfg(target_os = "macos")]
use agenturm_storage_service_contract::native::MAX_FRAME_BYTES;
use agenturm_storage_service_contract::native::SOCKET_NAME;
use agenturm_store::Store;
#[cfg(target_os = "macos")]
use agenturm_store::{ContentKind, SessionQuery};
use std::fs;
use std::io::Read;
#[cfg(target_os = "macos")]
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn scratch_root(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // macOS sockaddr_un paths are limited to 104 bytes. Keep scratch roots
    // short on Darwin while still passing the service's direct canonical root
    // check. Atomic sequence + PID + nanos plus create_new retries avoids
    // coarse-clock collisions between parallel tests.
    #[cfg(target_os = "macos")]
    let base = PathBuf::from("/private/tmp");
    #[cfg(not(target_os = "macos"))]
    let base = std::env::temp_dir();
    loop {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = base.join(format!(
            "d30b-{tag}-{}-{:09}-{}",
            std::process::id(),
            nonce % 1_000_000_000,
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return fs::canonicalize(&root).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("create native listener root {}: {error}", root.display()),
        }
    }
}

fn create_roots(root: &Path) -> (PathBuf, PathBuf) {
    let root = fs::canonicalize(root).unwrap();
    let data = root.join("data");
    let transport = root.join("transport");
    fs::create_dir(&data).unwrap();
    fs::create_dir(&transport).unwrap();
    // Hosted macOS runners place /private/tmp in the wheel group, so newly
    // created fixture directories can inherit wheel instead of this process's
    // effective group. The test user owns these directories and may chgrp them
    // to its own effective GID; make that explicit instead of requiring root
    // setup on the runner. Product group/mode ownership checks stay unchanged.
    // SAFETY: getegid accepts no pointers.
    let gid = unsafe { libc::getegid() };
    for path in [&root, &data, &transport] {
        std::os::unix::fs::chown(path, None, Some(gid)).unwrap();
    }
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&transport, fs::Permissions::from_mode(0o2710)).unwrap();
    (data, transport)
}

fn wait_success_within(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Fixture {
    root: PathBuf,
    child: Option<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn wait_socket(child: &mut Child, socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        if child.try_wait().unwrap().is_some() {
            let mut error = String::new();
            child
                .stderr
                .as_mut()
                .unwrap()
                .read_to_string(&mut error)
                .unwrap();
            panic!("native listener exited before it created the socket: {error}");
        }
        assert!(Instant::now() < deadline, "native listener did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn native_mode_creates_private_fresh_store_and_denies_its_own_uid() {
    // SAFETY: credential getters take no arguments.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let mut fixture = Fixture {
        root: scratch_root("listener"),
        child: None,
    };
    let root = fixture.root.clone();
    let (data, transport) = create_roots(&root);
    fixture.root = root;
    let socket = transport.join(SOCKET_NAME);
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm-storage-service"));
    command
        .arg("--data-root")
        .arg(&data)
        .arg("--transport-dir")
        .arg(&transport)
        .args([
            "--receiver-id",
            "receiver:native",
            "--client-uid",
            &(uid + 1).to_string(),
            "--client-gid",
            &gid.to_string(),
            "--native-sources",
            "harness.test",
            "--max-connections",
            "1",
        ])
        .stderr(Stdio::piped());
    fixture.child = Some(command.spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    wait_socket(child, &socket);
    let info = fs::symlink_metadata(&socket).unwrap();
    assert_eq!(
        (info.uid(), info.gid(), info.mode() & 0o7777),
        (uid, gid, 0o660)
    );
    assert!(!transport.join("agenturm-storage-v1.sock").exists());
    let database = data.join("history.sqlite");
    let metadata = fs::symlink_metadata(&database).unwrap();
    assert_eq!((metadata.uid(), metadata.mode() & 0o7777), (uid, 0o600));
    let mut impostor = UnixStream::connect(&socket).unwrap();
    impostor
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    assert_eq!(impostor.read(&mut [0]).unwrap(), 0);
    assert!(child.wait().unwrap().success());
    assert!(!socket.exists());
    assert!(
        Store::open_read_only(&database)
            .unwrap()
            .observations()
            .unwrap()
            .is_empty()
    );

    fixture.child = Some(command.spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    wait_socket(child, &socket);
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(socket.exists(), "SIGKILL must leave a stale endpoint");

    fixture.child = Some(command.spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    let restart_deadline = Instant::now() + Duration::from_secs(5);
    let mut impostor = loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => break stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && Instant::now() < restart_deadline =>
            {
                assert!(child.try_wait().unwrap().is_none(), "native restart failed");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("native restart did not reclaim its socket: {error}"),
        }
    };
    impostor
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    assert_eq!(impostor.read(&mut [0]).unwrap(), 0);
    assert!(child.wait().unwrap().success());
    assert!(!socket.exists());

    fs::write(&socket, b"unrelated file").unwrap();
    assert!(!command.output().unwrap().status.success());
    assert_eq!(fs::read(&socket).unwrap(), b"unrelated file");
    fs::remove_file(&socket).unwrap();
    std::os::unix::fs::symlink(&database, &socket).unwrap();
    assert!(!command.output().unwrap().status.success());
    assert!(fs::symlink_metadata(&socket).unwrap().is_symlink());
    fs::remove_file(&socket).unwrap();
    let foreign_listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o660)).unwrap();
    assert!(!command.output().unwrap().status.success());
    assert!(socket.exists());
    drop(foreign_listener);
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!command.output().unwrap().status.success());
    assert!(socket.exists());
}

#[test]
fn native_service_holds_exclusive_locks_bounds_shutdown_and_preserves_replacements() {
    // SAFETY: credential getters take no arguments.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let mut fixture = Fixture {
        root: scratch_root("lifecycle"),
        child: None,
    };
    let root = fixture.root.clone();
    let (data, transport) = create_roots(&root);
    fixture.root = root;
    let socket = transport.join(SOCKET_NAME);
    let database = data.join("history.sqlite");
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm-storage-service"));
        command
            .arg("--data-root")
            .arg(&data)
            .arg("--transport-dir")
            .arg(&transport)
            .args([
                "--receiver-id",
                "receiver:native",
                "--client-uid",
                &(uid + 1).to_string(),
                "--client-gid",
                &gid.to_string(),
                "--native-sources",
                "harness.test",
            ])
            .stderr(Stdio::piped());
        command
    };
    fixture.child = Some(command().spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    wait_socket(child, &socket);

    // A second service cannot take the same transport instance lock.
    let competing = command().output().unwrap();
    assert!(!competing.status.success());
    assert!(
        !socket.exists()
            || fs::symlink_metadata(&socket)
                .unwrap()
                .file_type()
                .is_socket()
    );

    // D-015 writer arbitration: the running service owns the only writer
    // lease, while an independent process may still open the history read-only.
    assert!(Store::open_collector(&database).is_err());
    let reader = Store::open_read_only(&database).unwrap();
    let identity = reader.history_identity().unwrap();
    assert_eq!(identity.len(), 32);
    drop(reader);

    // Replacing the endpoint while running must not let service shutdown
    // unlink an unrelated replacement pathname.
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, b"replacement").unwrap();
    // SAFETY: child.id() is a live child process in our process group.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(sent, 0);
    assert!(wait_success_within(child, Duration::from_secs(3)));
    assert!(child.wait().is_ok());
    fixture.child = None;
    assert_eq!(fs::read(&socket).unwrap(), b"replacement");

    // A clean shutdown releases the lock and removes its own endpoint so the
    // service can restart and stop again within the bounded signal loop.
    fs::remove_file(&socket).unwrap();
    fixture.child = Some(command().spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    wait_socket(child, &socket);
    // SAFETY: child.id() is a live child process in our process group.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(sent, 0);
    assert!(wait_success_within(child, Duration::from_secs(3)));
    assert!(child.wait().is_ok());
    fixture.child = None;
    assert!(!socket.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn darwin_same_user_peer_is_verified_for_configured_roles_and_bounds_requests() {
    // SAFETY: credential getters take no arguments.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let mut fixture = Fixture {
        root: scratch_root("darwin"),
        child: None,
    };
    let root = fixture.root.clone();
    let (data, transport) = create_roots(&root);
    fixture.root = root;
    let socket = transport.join(SOCKET_NAME);
    let identity_arg = format!("{uid}:{gid}");
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm-storage-service"));
    command
        .arg("--data-root")
        .arg(&data)
        .arg("--transport-dir")
        .arg(&transport)
        .args([
            "--receiver-id",
            "receiver:native",
            "--client-uid",
            &uid.to_string(),
            "--client-gid",
            &gid.to_string(),
            "--native-sources",
            "harness.test",
            "--native-reader",
            &identity_arg,
        ])
        .stderr(Stdio::piped());
    fixture.child = Some(command.spawn().unwrap());
    let child = fixture.child.as_mut().unwrap();
    wait_socket(child, &socket);

    // A verified same-user peer that sends an oversized native frame is
    // rejected before any reply is produced and the service stays available.
    let mut raw = UnixStream::connect(&socket).unwrap();
    raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    raw.write_all(&((MAX_FRAME_BYTES as u32) + 1).to_be_bytes())
        .unwrap();
    raw.shutdown(std::net::Shutdown::Write).unwrap();
    let mut byte = [0_u8; 1];
    assert_eq!(raw.read(&mut byte).unwrap(), 0);

    // A client expecting a different service UID rejects the real server
    // before sending request bytes; it does not trust its config or server
    // self-reporting.
    let wrong_service = NativeStore::new(&socket, "receiver:native", uid + 1, gid).unwrap();
    assert!(matches!(
        wrong_service.history_identity(),
        Err(NativeClientError::Transport(_))
    ));

    // A legitimate same-user peer gets the union of only its configured
    // roles: collector reads/admission and the explicitly configured reader.
    let store = NativeStore::new(&socket, "receiver:native", uid, gid).unwrap();
    let history_identity = store.history_identity().unwrap();
    assert_eq!(history_identity.len(), 32);
    let bound = store
        .clone()
        .with_workspace_identity(&history_identity)
        .unwrap();
    assert!(
        bound
            .query_sessions(&SessionQuery::latest(1))
            .unwrap()
            .sessions
            .is_empty()
    );
    assert!(matches!(
        bound
            .reader_history(ReaderHistoryRequest::Identity)
            .unwrap(),
        ReaderHistoryReply::Identity(identity) if identity == history_identity
    ));
    let wrong_receiver = NativeStore::new(&socket, "receiver:wrong", uid, gid).unwrap();
    assert!(wrong_receiver.history_identity().is_err());

    // Grant administration was not configured for this same-user identity.
    let binding = GrantBinding {
        source_id: ExtensionId::parse("harness.test").unwrap(),
        kind: ContentKind::PiUserText,
        source_fingerprint: [0; 32],
    };
    assert!(matches!(
        bound.approve_grant(&binding),
        Err(NativeClientError::Admin(AdminFailure::Unauthorized))
    ));

    let child = fixture.child.as_mut().unwrap();
    // SAFETY: child.id() is a live child process in our process group.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    assert_eq!(sent, 0);
    assert!(wait_success_within(child, Duration::from_secs(3)));
    assert!(child.wait().is_ok());
    fixture.child = None;
    assert!(!socket.exists());
}
