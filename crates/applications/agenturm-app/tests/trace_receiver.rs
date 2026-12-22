#![cfg(any(target_os = "linux", target_os = "macos"))]

use agenturm_kernel::{Observation, ObservationKind, ObservationQuery, ObservationStore};
use agenturm_store::Store;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const SOURCE: &str = "otlp.receiver-fixture";
const PRIVATE_SOURCE: &str = "otlp.private-fixture";
const TRACE: &str = "0123456789abcdef0123456789abcdef";
const SPAN: &str = "1111111111111111";
const SESSION: &str = "receiver-session";
const SECRET: &str = "synthetic-private-sentinel-do-not-leak";
const PRIVATE_OUTPUT: &str = "synthetic-private-output-sentinel";
const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "agenturm-trace-receiver-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn receiver_command(db: &Path, source: &str, listen: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .args(["serve-traces", "--listen", listen, "--db"])
        .arg(db)
        .args(["--source-id", source]);
    command
}

struct Receiver {
    child: Child,
    stdout: BufReader<ChildStdout>,
    address: SocketAddr,
}

struct Stopped {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Receiver {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut receiver = Self {
            child,
            stdout,
            address: "127.0.0.1:0".parse().unwrap(),
        };
        let mut line = String::new();
        receiver.stdout.read_line(&mut line).unwrap();
        if line.is_empty() {
            let _ = receiver.child.kill();
            let mut stderr = String::new();
            if let Some(mut pipe) = receiver.child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            let _ = receiver.child.wait();
            panic!("receiver did not start: {stderr}");
        }
        receiver.address = line
            .trim_end()
            .strip_prefix("Listening for OTLP traces at http://")
            .unwrap()
            .strip_suffix("/v1/traces")
            .unwrap()
            .parse()
            .unwrap();
        assert!(receiver.address.ip().is_loopback());
        assert_ne!(receiver.address.port(), 0);
        receiver
    }

    fn stop(mut self) -> Stopped {
        // SAFETY: the PID belongs to this test's live, unreaped child.
        assert_eq!(
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) },
            0
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "receiver did not stop after SIGTERM"
            );
            thread::sleep(Duration::from_millis(20));
        };
        let mut stdout = Vec::new();
        self.stdout.read_to_end(&mut stdout).unwrap();
        let mut stderr = Vec::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut stderr)
            .unwrap();
        Stopped {
            status,
            stdout,
            stderr,
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

fn post(
    address: SocketAddr,
    path: &str,
    content_type: &str,
    body: &[u8],
    authorization: Option<&str>,
) -> String {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let authorization =
        authorization.map_or_else(String::new, |value| format!("Authorization: {value}\r\n"));
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{authorization}Connection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn attr(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

fn trace_body(attributes: Vec<Value>) -> String {
    json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
        "traceId": TRACE,
        "spanId": SPAN,
        "name": "fixture.span",
        "status": {"code": 1, "message": SECRET},
        "startTimeUnixNano": "1750000000000000000",
        "endTimeUnixNano": "1750000000000000001",
        "attributes": attributes,
    }]}]}]})
    .to_string()
}

fn source_rows(db: &Path, source: &str) -> Vec<Observation> {
    let store = Store::open_read_only(db).unwrap();
    let mut query = ObservationQuery::latest(64);
    query.harness_id = Some(source.into());
    ObservationStore::query_observations(&store, &query)
        .unwrap()
        .observations
}

fn source_cursor(db: &Path, source: &str) -> Option<String> {
    Store::open_read_only(db)
        .unwrap()
        .source_cursor(source)
        .unwrap()
}

fn assert_span_rows(db: &Path, source: &str) {
    let rows = source_rows(db, source);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.harness_id.as_str() == source));
    assert!(rows.iter().all(|row| {
        row.identity.session_id.as_deref() == Some(SESSION)
            && row.identity.turn_id.is_none()
            && row.identity.worker_id.is_none()
    }));
    let span = rows
        .iter()
        .find_map(|row| match &row.kind {
            ObservationKind::TraceSpan(span) => Some(span),
            _ => None,
        })
        .expect("trace span observation");
    assert_eq!(span.trace_id, TRACE);
    assert_eq!(span.span_id, SPAN);
}

fn assert_bytes_omit_secrets(bytes: &[u8]) {
    for secret in [SECRET, PRIVATE_OUTPUT, TOKEN] {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "receiver output leaked a synthetic private sentinel"
        );
    }
}

fn sorted_entries(directory: &Path) -> Vec<String> {
    let mut entries = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

fn assert_text_omits_secrets(text: &str) {
    for secret in [SECRET, PRIVATE_OUTPUT, TOKEN] {
        assert!(
            !text.contains(secret),
            "receiver output leaked a synthetic private sentinel"
        );
    }
}

fn assert_database_omits_secret(db: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        if let Ok(bytes) = fs::read(PathBuf::from(path)) {
            assert!(
                !bytes
                    .windows(SECRET.len())
                    .any(|window| window == SECRET.as_bytes()),
                "history omitted private payload text only when capture is off"
            );
        }
    }
}

fn assert_port_released(address: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if TcpStream::connect_timeout(&address, Duration::from_millis(250)).is_err() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "receiver port {address} was not released"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn otlp_json_receiver_replays_once_and_restarts_without_duplicates() {
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let receiver = Receiver::start(receiver_command(&db, SOURCE, "127.0.0.1:0"));
    let address = receiver.address;

    // Private payload capture is disabled by default even with an otherwise
    // valid scoped span.
    let private = trace_body(vec![
        attr("session.id", SESSION),
        attr("agenturm.payload.input", SECRET),
    ]);
    let rejected = post(
        address,
        "/v1/traces",
        "application/json",
        private.as_bytes(),
        None,
    );
    assert!(rejected.starts_with("HTTP/1.1 400"), "{rejected}");
    assert_text_omits_secrets(&rejected);
    if db.exists() {
        assert!(source_rows(&db, SOURCE).is_empty());
    }

    let body = trace_body(vec![
        attr("session.id", SESSION),
        attr("gen_ai.input.messages", SECRET),
    ]);
    let response = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        None,
    );
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert_text_omits_secrets(&response);
    assert_span_rows(&db, SOURCE);
    let cursor = source_cursor(&db, SOURCE).expect("OTLP cursor");
    assert!(cursor.starts_with("otlp-json/1:"));
    assert_database_omits_secret(&db);

    // A duplicate replay is acknowledged without adding rows or moving the
    // durable cursor.
    let replay = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        None,
    );
    assert!(replay.starts_with("HTTP/1.1 200 OK"), "{replay}");
    assert_text_omits_secrets(&replay);
    assert_span_rows(&db, SOURCE);
    assert_eq!(source_cursor(&db, SOURCE), Some(cursor.clone()));

    let malformed = format!(
        "{{\"resourceSpans\":[{{\"scopeSpans\":[{{\"spans\":[{{\"traceId\":\"{TRACE}\",\"secret\":\"{SECRET}\""
    );
    let malformed_response = post(
        address,
        "/v1/traces",
        "application/json",
        malformed.as_bytes(),
        None,
    );
    assert!(
        malformed_response.starts_with("HTTP/1.1 400"),
        "{malformed_response}"
    );
    assert_text_omits_secrets(&malformed_response);
    assert_span_rows(&db, SOURCE);
    assert_eq!(source_cursor(&db, SOURCE), Some(cursor.clone()));

    let stopped = receiver.stop();
    assert!(
        stopped.status.success(),
        "receiver status {:?}: {}",
        stopped.status,
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_bytes_omit_secrets(&stopped.stdout);
    assert_bytes_omit_secrets(&stopped.stderr);
    assert_port_released(address);
    assert!(Store::open_collector(&db).is_ok(), "writer lease released");

    // Restart on the same disposable loopback port. A replay of the earlier
    // batch must still add no rows and leave the cursor unchanged.
    let second = Receiver::start(receiver_command(
        &db,
        SOURCE,
        &format!("127.0.0.1:{}", address.port()),
    ));
    assert_eq!(second.address, address);
    let restarted_replay = post(
        second.address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        None,
    );
    assert!(
        restarted_replay.starts_with("HTTP/1.1 200 OK"),
        "{restarted_replay}"
    );
    assert_span_rows(&db, SOURCE);
    assert_eq!(source_cursor(&db, SOURCE), Some(cursor));
    assert_database_omits_secret(&db);
    let stopped = second.stop();
    assert!(
        stopped.status.success(),
        "receiver status {:?}: {}",
        stopped.status,
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_bytes_omit_secrets(&stopped.stdout);
    assert_bytes_omit_secrets(&stopped.stderr);
    assert_port_released(address);
    assert!(Store::open_collector(&db).is_ok(), "writer lease released");
}

fn run(db: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(args)
        .arg("--db")
        .arg(db)
        .output()
        .unwrap()
}

fn check(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn authenticated_receiver_requires_token_and_keeps_payloads_opt_in() {
    assert_eq!(TOKEN.len(), 64);
    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    let token_path = scratch.0.join("producer.token");
    fs::write(&token_path, format!("{TOKEN}\n")).unwrap();
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();

    let unsafe_token = scratch.0.join("unsafe.token");
    fs::write(&unsafe_token, TOKEN).unwrap();
    fs::set_permissions(&unsafe_token, fs::Permissions::from_mode(0o644)).unwrap();
    let rejected_start = receiver_command(&db, PRIVATE_SOURCE, "127.0.0.1:0")
        .args(["--payload-scope", "standalone", "--token-file"])
        .arg(&unsafe_token)
        .output()
        .unwrap();
    assert!(!rejected_start.status.success());
    let stderr = String::from_utf8_lossy(&rejected_start.stderr);
    assert!(stderr.contains("owner-only regular file"), "{stderr}");
    assert_text_omits_secrets(&stderr);
    assert!(!db.exists());

    let mut command = receiver_command(&db, PRIVATE_SOURCE, "127.0.0.1:0");
    command
        .args(["--payload-scope", "standalone", "--token-file"])
        .arg(&token_path);
    let receiver = Receiver::start(command);
    let address = receiver.address;
    let body = trace_body(vec![
        attr("session.id", SESSION),
        attr("agenturm.payload.input", SECRET),
        attr("agenturm.payload.output", PRIVATE_OUTPUT),
    ]);

    let no_auth = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        None,
    );
    assert!(no_auth.starts_with("HTTP/1.1 401"), "{no_auth}");
    assert_text_omits_secrets(&no_auth);
    let wrong_token = format!("Bearer {}", "f".repeat(64));
    let wrong = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        Some(&wrong_token),
    );
    assert!(wrong.starts_with("HTTP/1.1 401"), "{wrong}");
    assert_text_omits_secrets(&wrong);
    if db.exists() {
        assert!(source_rows(&db, PRIVATE_SOURCE).is_empty());
    }

    let auth = format!("Bearer {TOKEN}");
    let accepted = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        Some(&auth),
    );
    assert!(accepted.starts_with("HTTP/1.1 200 OK"), "{accepted}");
    assert_text_omits_secrets(&accepted);
    assert_span_rows(&db, PRIVATE_SOURCE);
    let cursor = source_cursor(&db, PRIVATE_SOURCE).expect("OTLP cursor");
    assert!(cursor.starts_with("otlp-json/1:"));
    let replay = post(
        address,
        "/v1/traces",
        "application/json",
        body.as_bytes(),
        Some(&auth),
    );
    assert!(replay.starts_with("HTTP/1.1 200 OK"), "{replay}");
    assert_span_rows(&db, PRIVATE_SOURCE);
    assert_eq!(source_cursor(&db, PRIVATE_SOURCE), Some(cursor));

    let stopped = receiver.stop();
    assert!(
        stopped.status.success(),
        "receiver status {:?}: {}",
        stopped.status,
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_bytes_omit_secrets(&stopped.stdout);
    assert_bytes_omit_secrets(&stopped.stderr);
    assert_port_released(address);
    assert!(Store::open_collector(&db).is_ok(), "writer lease released");

    let metadata = run(&db, &["query", "--harness-id", PRIVATE_SOURCE]);
    assert_text_omits_secrets(&check(metadata));

    let snapshot: Value = serde_json::from_str(&check(run(
        &db,
        &[
            "trace-payload",
            "snapshot",
            "--source-id",
            PRIVATE_SOURCE,
            "--session-id",
            SESSION,
        ],
    )))
    .unwrap();
    let selection = json!({
        "history_identity": snapshot["history_identity"],
        "snapshot_id": snapshot["snapshot_id"],
        "binding": {"source_id": PRIVATE_SOURCE},
        "trace_id": TRACE,
        "span_id": SPAN,
        "session_id": SESSION,
    });
    let selection_path = scratch.0.join("selection.json");
    fs::write(&selection_path, selection.to_string()).unwrap();
    let preview_before = run(
        &db,
        &[
            "trace-payload",
            "preview",
            "--selection",
            selection_path.to_str().unwrap(),
        ],
    );
    assert!(!preview_before.status.success());
    assert_text_omits_secrets(&String::from_utf8_lossy(&preview_before.stderr));
    check(run(
        &db,
        &[
            "trace-payload",
            "grant",
            "--source-id",
            PRIVATE_SOURCE,
            "--payload-scope",
            "standalone",
        ],
    ));
    let preview: Value = serde_json::from_str(&check(run(
        &db,
        &[
            "trace-payload",
            "preview",
            "--selection",
            selection_path.to_str().unwrap(),
        ],
    )))
    .unwrap();
    assert_eq!(preview["payload"]["input"], SECRET);
    assert_eq!(preview["payload"]["output"], PRIVATE_OUTPUT);
}

#[test]
fn receiver_auth_boundaries_require_configured_bearer_and_write_no_token_file() {
    let scratch = Scratch::new();
    let work = scratch.0.join("work");
    let home = scratch.0.join("home");
    let state = scratch.0.join("state");
    let tokens = scratch.0.join("tokens");
    let db_dir = scratch.0.join("db");
    for directory in [&work, &home, &state, &tokens, &db_dir] {
        fs::create_dir(directory).unwrap();
    }
    let token_path = tokens.join("producer.token");
    let token_content = format!("{TOKEN}\n");
    fs::write(&token_path, &token_content).unwrap();
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();

    // Without a token file, generic OTLP is accepted unauthenticated, while
    // private payload capture remains disabled and no token file is created.
    let db = db_dir.join("history.sqlite");
    let mut generic = receiver_command(&db, SOURCE, "127.0.0.1:0");
    generic
        .current_dir(&work)
        .env("HOME", &home)
        .env("XDG_STATE_HOME", &state);
    let receiver = Receiver::start(generic);
    let generic_body = trace_body(vec![attr("session.id", SESSION)]);
    let accepted = post(
        receiver.address,
        "/v1/traces",
        "application/json",
        generic_body.as_bytes(),
        None,
    );
    assert!(accepted.starts_with("HTTP/1.1 200 OK"), "{accepted}");
    assert_text_omits_secrets(&accepted);
    assert_span_rows(&db, SOURCE);
    let private_body = trace_body(vec![
        attr("session.id", SESSION),
        attr("agenturm.payload.input", SECRET),
    ]);
    let rejected = post(
        receiver.address,
        "/v1/traces",
        "application/json",
        private_body.as_bytes(),
        None,
    );
    assert!(rejected.starts_with("HTTP/1.1 400"), "{rejected}");
    assert_text_omits_secrets(&rejected);
    assert_span_rows(&db, SOURCE);
    assert_database_omits_secret(&db);
    let stopped = receiver.stop();
    assert!(
        stopped.status.success(),
        "receiver status {:?}: {}",
        stopped.status,
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_bytes_omit_secrets(&stopped.stdout);
    assert_bytes_omit_secrets(&stopped.stderr);
    assert!(sorted_entries(&work).is_empty());
    assert!(sorted_entries(&home).is_empty());
    assert!(sorted_entries(&state).is_empty());
    assert_eq!(sorted_entries(&tokens), vec!["producer.token"]);
    assert_eq!(fs::read(&token_path).unwrap(), token_content.as_bytes());
    assert!(
        sorted_entries(&db_dir).iter().all(|name| {
            name.starts_with("history.sqlite") || name == ".history.sqlite.agenturm-writer.lock"
        }),
        "receiver created an unexpected file beside its database: {:?}",
        sorted_entries(&db_dir)
    );

    // Private capture flags are rejected without a paired token file.
    let rejected_db = db_dir.join("rejected.sqlite");
    let token_text = token_path.to_str().unwrap();
    for extra in [
        vec!["--payload-scope", "standalone"],
        vec!["--capture-log-text", "--payload-scope", "standalone"],
        vec!["--token-file", token_text],
    ] {
        let output = receiver_command(&rejected_db, PRIVATE_SOURCE, "127.0.0.1:0")
            .current_dir(&work)
            .env("HOME", &home)
            .env("XDG_STATE_HOME", &state)
            .args(&extra)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{extra:?}");
        assert!(!rejected_db.exists());
        assert_text_omits_secrets(&String::from_utf8_lossy(&output.stderr));
    }

    // With a token file, every request requires the matching bearer header,
    // and the receiver still writes no token files of its own.
    let private_db = db_dir.join("private.sqlite");
    let mut private = receiver_command(&private_db, PRIVATE_SOURCE, "127.0.0.1:0");
    private
        .current_dir(&work)
        .env("HOME", &home)
        .env("XDG_STATE_HOME", &state)
        .args(["--payload-scope", "standalone", "--token-file"])
        .arg(&token_path);
    let receiver = Receiver::start(private);
    let wrong = format!("Bearer {}", "f".repeat(64));
    for path in ["/v1/traces", "/v1/logs", "/v1/metrics"] {
        for authorization in [None, Some(wrong.as_str())] {
            let response = post(
                receiver.address,
                path,
                "application/json",
                private_body.as_bytes(),
                authorization,
            );
            assert!(response.starts_with("HTTP/1.1 401"), "{path}: {response}");
            assert_text_omits_secrets(&response);
        }
    }
    let bearer = format!("Bearer {TOKEN}");
    let accepted = post(
        receiver.address,
        "/v1/traces",
        "application/json",
        private_body.as_bytes(),
        Some(&bearer),
    );
    assert!(accepted.starts_with("HTTP/1.1 200 OK"), "{accepted}");
    assert_text_omits_secrets(&accepted);
    assert_span_rows(&private_db, PRIVATE_SOURCE);
    let stopped = receiver.stop();
    assert!(
        stopped.status.success(),
        "receiver status {:?}: {}",
        stopped.status,
        String::from_utf8_lossy(&stopped.stderr)
    );
    assert_bytes_omit_secrets(&stopped.stdout);
    assert_bytes_omit_secrets(&stopped.stderr);
    assert!(sorted_entries(&work).is_empty());
    assert!(sorted_entries(&home).is_empty());
    assert!(sorted_entries(&state).is_empty());
    assert_eq!(sorted_entries(&tokens), vec!["producer.token"]);
    assert_eq!(fs::read(&token_path).unwrap(), token_content.as_bytes());
    assert!(
        sorted_entries(&db_dir).iter().all(|name| {
            name.starts_with("history.sqlite")
                || name == ".history.sqlite.agenturm-writer.lock"
                || name.starts_with("private.sqlite")
                || name == ".private.sqlite.agenturm-writer.lock"
        }),
        "receiver created an unexpected file beside its database: {:?}",
        sorted_entries(&db_dir)
    );
}

#[test]
fn watch_collector_survives_an_occupied_otlp_port_and_shuts_down_cleanly() {
    let scratch = Scratch::new();
    let occupied = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    let unavailable_host = env!("CARGO_BIN_EXE_agenturm");
    let source_root = scratch.0.join("source-root");
    fs::create_dir(&source_root).unwrap();
    let config = scratch.0.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugin_host": unavailable_host,
            "sources": [{
                "plugin_id": "fixture.source",
                "adapter": unavailable_host,
                "source_root": source_root,
                "source_id": "harness.fixture",
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    let history = scratch.0.join("history");
    fs::create_dir(&history).unwrap();
    let db = history.join("history.sqlite");
    let mut child = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(["collect", "--config"])
        .arg(&config)
        .arg("--db")
        .arg(&db)
        .args(["--watch", "--interval-ms", "100"])
        .env("AGENTURM_COLLECTOR_OTLP", "1")
        .env("AGENTURM_OTLP_PORT", port.to_string())
        .env("HOME", &scratch.0)
        .env("XDG_STATE_HOME", scratch.0.join("state"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut reports = 0;
    while reports < 2 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = if remaining.is_zero() {
            None
        } else {
            receiver.recv_timeout(remaining).ok()
        };
        let Some(line) = line else {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let mut stderr = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut stderr);
            panic!("collector did not keep reporting with an occupied OTLP port: {stderr}");
        };
        if line.contains("1 source checked") {
            assert!(line.contains("1 source failure"), "{line}");
            reports += 1;
        }
    }
    let occupied_address = occupied.local_addr().unwrap();
    assert!(TcpStream::connect_timeout(&occupied_address, Duration::from_millis(500)).is_ok());
    // SAFETY: the PID belongs to this test's live, unreaped child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "collector did not stop after SIGTERM"
        );
        thread::sleep(Duration::from_millis(20));
    };
    reader.join().unwrap();
    let remaining = receiver.try_iter().collect::<Vec<_>>().join("");
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(1), "{status:?}: {stderr}");
    assert!(remaining.contains("Stopped after"), "{remaining}");
    assert!(
        stderr.contains("Local OTLP receiver unavailable"),
        "{stderr}"
    );
    assert!(stderr.contains("bind trace receiver"), "{stderr}");
    assert_text_omits_secrets(&stderr);
    assert!(TcpStream::connect_timeout(&occupied_address, Duration::from_millis(250)).is_ok());
    drop(occupied);
    assert_port_released(SocketAddr::from(([127, 0, 0, 1], port)));
    assert!(Store::open_collector(&db).is_ok(), "writer lease released");
}
