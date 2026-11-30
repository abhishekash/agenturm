#![cfg(target_os = "linux")]

use agenturm_store::{ObservationKind, SessionQuery, Store, StoreError};
use serde_json::{Value, json};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOURCE: &str = "harness.service-fixture";
// This source has no registered display name. The roster must show a human
// fallback; the exact source and cursor are checked via the durable store.
const NATIVE_ROSTER_ROW: &str = "›   Agent session";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "agenturm-persistent-{}-{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(root.join("xdg-state/agenturm-rust")).unwrap();
        let systemctl = root.join("systemctl");
        fs::write(
            &systemctl,
            concat!(
                "#!/bin/sh\n",
                "printf '%s\\n' \"$*\" >> \"$HOME/systemctl.calls\"\n",
                "[ \"${AGENTURM_FIXTURE_NO_MANAGER:-0}\" -eq 0 ]\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o700)).unwrap();
        let host = root.join("fixture-host");
        fs::write(&host, include_str!("fixtures/persistent_source.py")).unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.join("native"), "1").unwrap();
        fs::write(
            root.join("sources.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "plugin_host": host,
                "sources": [{
                    "plugin_id": "fixture.source", "adapter": "/bin/true",
                    "source_root": root.join("native"), "source_id": SOURCE,
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        Self(root)
    }

    fn db(&self) -> PathBuf {
        self.0.join("xdg-state/agenturm-rust/history.sqlite")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.0.clone()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
        command
            .env("HOME", &self.0)
            .env("XDG_STATE_HOME", self.0.join("xdg-state"))
            .env("XDG_CONFIG_HOME", self.0.join("xdg-config"))
            .env("XDG_RUNTIME_DIR", self.0.join("xdg-runtime"))
            .env("TERM", "xterm")
            .env("PATH", path)
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AGENTURM_CONTENT_CONFIG");
        command
    }

    fn watch(&self, port: u16) -> Command {
        let mut command = self.command();
        command
            .args(["collect", "--config"])
            .arg(self.0.join("sources.json"))
            .arg("--db")
            .arg(self.db())
            .args(["--watch", "--interval-ms", "100"])
            .env("AGENTURM_COLLECTOR_OTLP", "1")
            .env("AGENTURM_OTLP_PORT", port.to_string());
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Ignore rendition changes between adjacent glyphs, but never concatenate
// text across a cursor movement. This test watches the populated native row.
fn without_rendition(output: &[u8]) -> Vec<u8> {
    let mut text = Vec::with_capacity(output.len());
    let mut rest = output;
    while let Some((&byte, tail)) = rest.split_first() {
        if let Some(parameters) = rest.strip_prefix(b"\x1b[") {
            let n = parameters
                .iter()
                .take_while(|b| matches!(b, b'0'..=b'9' | b';' | b':'))
                .count();
            if parameters.get(n) == Some(&b'm') {
                rest = &parameters[n + 1..];
                continue;
            }
        }
        text.push(byte);
        rest = tail;
    }
    text
}

struct Cockpit {
    process: Daemon,
    terminal: fs::File,
    output: Vec<u8>,
}

impl Cockpit {
    fn launch(mut command: Command) -> Self {
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: 36,
            ws_col: 140,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty initializes both output descriptors on success.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            },
            0
        );
        // SAFETY: the successful call returned unique, owned descriptors.
        let (master, slave) =
            unsafe { (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave)) };
        // SAFETY: descriptors stay open; these fcntl commands take integer flags.
        unsafe {
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                0
            );
            assert_eq!(
                libc::fcntl(slave.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
                0
            );
            assert_eq!(
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK),
                0
            );
        }
        let process = command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        Self {
            process: Daemon(process),
            terminal: master,
            output: Vec::new(),
        }
    }

    fn wait_for(&mut self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut buffer = [0; 4096];
        while !without_rendition(&self.output)
            .windows(needle.len())
            .any(|window| window == needle.as_bytes())
        {
            match self.terminal.read(&mut buffer) {
                Ok(amount) => self.output.extend_from_slice(&buffer[..amount]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!(
                    "cockpit PTY: {error}: {}",
                    String::from_utf8_lossy(&self.output)
                ),
            }
            assert!(
                Instant::now() < deadline,
                "missing {needle}: {}",
                String::from_utf8_lossy(&self.output)
            );
        }
    }

    fn quit(mut self) {
        self.terminal.write_all(b"q").unwrap();
        assert!(wait_until(|| self.process.0.try_wait().unwrap()).success());
    }
}

struct Daemon(Child);

impl Daemon {
    fn launch(fixture: &Fixture, port: u16) -> Self {
        Self(fixture.watch(port).stdout(Stdio::null()).spawn().unwrap())
    }

    fn stop(&mut self) {
        // SAFETY: the PID belongs to this test's live, unreaped child.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        wait_until(|| self.0.try_wait().unwrap());
        assert!(self.0.wait().unwrap().success());
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn wait_until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "fixture did not become ready");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn reserve_port() -> TcpListener {
    TcpListener::bind(("127.0.0.1", 0)).unwrap()
}

fn post(port: u16, path: &str, value: &Value) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let body = value.to_string();
    write!(stream, "POST /v1/{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn accepted(port: u16, path: &str, value: &Value) {
    let response = post(port, path, value);
    assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
    assert!(!response.contains("partialSuccess"), "{path}: {response}");
}

fn wait_for_ack(root: &Path, cursor: &str) {
    wait_until(|| {
        fs::read_to_string(root.join("native.ack"))
            .ok()
            .filter(|text| text == cursor)
    });
}

fn otlp_receipts(db: &Path) -> u64 {
    let connection =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    connection
        .query_row(
            "SELECT COUNT(*) FROM agenturm_ingest_receipts WHERE source_id='otlp.local'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

fn python_available() -> bool {
    Command::new("python3")
        .args(["-c", "import sys; sys.exit(sys.version_info < (3, 10))"])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[test]
fn no_user_manager_falls_back_to_one_embedded_owner() {
    if !python_available() {
        eprintln!("skipping framed source fixture: Python 3.10+ is unavailable");
        return;
    }
    let fixture = Fixture::new();
    let db = fixture.db();
    fs::copy(
        fixture.0.join("sources.json"),
        db.with_file_name("live-sources.json"),
    )
    .unwrap();
    let start = |port: u16| {
        let mut command = fixture.command();
        command
            .env("AGENTURM_FIXTURE_NO_MANAGER", "1")
            .env("AGENTURM_OTLP_PORT", port.to_string());
        Cockpit::launch(command)
    };
    let listener = reserve_port();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut first = start(port);
    first.wait_for(NATIVE_ROSTER_ROW);
    wait_until(|| TcpStream::connect(("127.0.0.1", port)).ok());
    wait_for_ack(&fixture.0, "1");
    assert!(
        matches!(Store::open_collector(&db), Err(StoreError::WriterLease(error)) if error.kind() == ErrorKind::WouldBlock)
    );

    let other = reserve_port();
    let other_port = other.local_addr().unwrap().port();
    drop(other);
    let mut second = start(other_port);
    second.wait_for(NATIVE_ROSTER_ROW);
    assert!(!fixture.0.join("systemctl.calls").exists());
    assert!(!fixture.0.join("xdg-config/systemd/user").exists());
    assert!(TcpStream::connect(("127.0.0.1", other_port)).is_err());
    second.quit();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    first.quit();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    assert!(Store::open_collector(&db).is_ok());
}

#[test]
fn watch_collects_with_no_cockpit_and_retains_receipts_across_restart() {
    if !python_available() {
        eprintln!("skipping framed source fixture: Python 3.10+ is unavailable");
        return;
    }
    let fixture = Fixture::new();
    let db = fixture.db();
    let port_guard = reserve_port();
    let port = port_guard.local_addr().unwrap().port();
    let install = fixture
        .command()
        .args(["service", "install", "--config"])
        .arg(fixture.0.join("sources.json"))
        .arg("--db")
        .arg(&db)
        .args(["--interval-ms", "100"])
        .env("AGENTURM_OTLP_PORT", port.to_string())
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    // The fixture manager records unit operations. Run its ExecStart as a
    // real child so an existing user manager/history is never touched.
    drop(port_guard);
    let mut daemon = Daemon::launch(&fixture, port);
    wait_for_ack(&fixture.0, "1");
    wait_until(|| TcpStream::connect(("127.0.0.1", port)).ok());

    // No cockpit is running while the daemon accepts all three OTLP signals
    // and polls the advanced native source.
    let stamp = now();
    let at = stamp.to_string();
    let attr = |key: &str, value: &str| json!({"key":key,"value":{"stringValue":value}});
    let traces = json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
        "traceId":"11111111111111111111111111111111", "spanId":"2222222222222222",
        "name":"agent.run", "startTimeUnixNano": at, "endTimeUnixNano": (stamp + 1).to_string(),
        "attributes":[attr("session.id", "fixture-otlp-session")]
    }]}]}]});
    let metrics = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[{
        "name":"fixture.gauge", "unit":"1", "gauge":{"dataPoints":[{"timeUnixNano":at,"asInt":"7"}]}
    }]}]}]});
    let logs = json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[{
        "eventName":"agent.activity", "severityNumber":9, "timeUnixNano":at,
        "attributes":[attr("session.id", "fixture-otlp-session"), attr("observatory.record_id", "fixture-log")]
    }]}]}]});
    accepted(port, "traces", &traces);
    accepted(port, "metrics", &metrics);
    accepted(port, "logs", &logs);
    fs::write(fixture.0.join("native.next"), "2").unwrap();
    fs::rename(fixture.0.join("native.next"), fixture.0.join("native")).unwrap();
    wait_for_ack(&fixture.0, "2");

    let mut first = Cockpit::launch(fixture.command());
    let mut second = Cockpit::launch(fixture.command());
    for reader in [&mut first, &mut second] {
        reader.wait_for(NATIVE_ROSTER_ROW);
        // This unnamed owner's trace leads its row. Ratatui can reuse cells
        // from "Agent session", so the full label isn't contiguous on the wire.
        reader.wait_for("Last:");
        reader.wait_for("trace");
    }
    let calls = wait_until(|| {
        let calls = fs::read_to_string(fixture.0.join("systemctl.calls")).unwrap();
        (calls
            .lines()
            .filter(|line| *line == "--user start agenturm-collector.service")
            .count()
            == 2)
            .then_some(calls)
    });
    assert_eq!(calls.matches("enable --now").count(), 1);
    assert!(!calls.contains("restart"));
    first.quit();
    second.quit();
    assert!(daemon.0.try_wait().unwrap().is_none());
    assert!(
        matches!(Store::open_collector(&db), Err(StoreError::WriterLease(err)) if err.kind() == ErrorKind::WouldBlock)
    );
    // A second watch cannot bind even another free port for this history.
    let unused = reserve_port();
    let other_port = unused.local_addr().unwrap().port();
    drop(unused);
    let duplicate = fixture.watch(other_port).output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("open store failed"));
    assert!(TcpStream::connect(("127.0.0.1", other_port)).is_err());

    let reader = Store::open_read_only(&db).unwrap();
    let rows = reader.observations().unwrap();
    assert!(
        rows.iter()
            .any(|(_, row)| matches!(row.kind, ObservationKind::MetricPoint(_)))
    );
    assert!(
        rows.iter()
            .any(|(_, row)| matches!(row.kind, ObservationKind::OtlpActivityLog(_)))
    );
    assert!(
        rows.iter()
            .any(|(_, row)| matches!(row.kind, ObservationKind::TraceSpan(_)))
    );
    let cursor = reader.source_cursor("otlp.local").unwrap();
    assert!(cursor.is_some());
    assert_eq!(reader.source_cursor(SOURCE).unwrap().as_deref(), Some("2"));
    let receipts = otlp_receipts(&db);
    assert_eq!(receipts, 3);

    daemon.stop();
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    let mut restarted = Daemon::launch(&fixture, port);
    wait_until(|| TcpStream::connect(("127.0.0.1", port)).ok());
    // Replay an earlier acknowledged export, not just the latest OTLP cursor.
    accepted(port, "traces", &traces);
    accepted(port, "logs", &logs);
    assert_eq!(reader.observations().unwrap().len(), rows.len());
    assert_eq!(reader.source_cursor("otlp.local").unwrap(), cursor);
    assert_eq!(reader.source_cursor(SOURCE).unwrap().as_deref(), Some("2"));
    assert_eq!(otlp_receipts(&db), receipts);
    fs::write(fixture.0.join("native.next"), "3").unwrap();
    fs::rename(fixture.0.join("native.next"), fixture.0.join("native")).unwrap();
    wait_for_ack(&fixture.0, "3");
    assert_eq!(reader.source_cursor(SOURCE).unwrap().as_deref(), Some("3"));
    let roster = reader.query_sessions(&SessionQuery::latest(10)).unwrap();
    let native = roster
        .sessions
        .iter()
        .find(|session| session.harness_id.as_str() == SOURCE)
        .unwrap();
    assert_eq!(native.review_version.retained_observations, 3);
    restarted.stop();
}
