//! Drives the live cockpit against a coordinator-seeded, disposable HOME.
#![cfg(target_os = "linux")]

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    native_review::{NativeRequest, NativeRequestKind, NativeRequestState},
};
use agenturm_store::{Store, WorkspaceAnchor, WorkspaceLedger};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const READY: &str = "agenturm-reference-fixture-v1";
const FIXTURE_ROWS: i64 = 1_000_000;
const SOURCE: &str = "harness.reference-cockpit";
const PULSE: &str = "reference-arrival";
const PULSE_TURN: &str = "arrival-turn";
const PERIOD: Duration = Duration::from_millis(100);
const BATCH_SIZE: u64 = 16;

#[test]
#[ignore = "requires a fresh million-observation fixture and the reference Python benchmark"]
fn reference_cockpit_under_ingest() {
    let python = env::var_os("AGENTURM_TEST_PYTHON").expect("set AGENTURM_TEST_PYTHON");
    let (home, db) = fixture();
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/benchmark-cockpit-reference.py");
    assert!(script.is_file(), "missing {}", script.display());

    let (requests, inbox) = mpsc::channel();
    let (outbox, replies) = mpsc::channel();
    let writer = thread::spawn(move || run_writer(&db, inbox, outbox));
    let result = replies
        .recv()
        .map_err(io::Error::other)
        .and_then(|_| run_benchmark(python, &script, &home, &requests, &replies));
    drop(requests);
    writer.join().expect("reference writer failed");
    result.expect("reference Python benchmark failed");
}

fn fixture() -> (PathBuf, PathBuf) {
    let supplied =
        PathBuf::from(env::var_os("AGENTURM_REFERENCE_HOME").expect("set AGENTURM_REFERENCE_HOME"));
    let home = supplied.canonicalize().expect("resolve fixture HOME");
    assert!(
        supplied.is_absolute() && home == supplied && home.is_dir(),
        "fixture HOME must be a real absolute directory"
    );
    assert!(
        ["/tmp", "/var/tmp", "/dev/shm"]
            .iter()
            .map(Path::new)
            .any(|root| home != root && home.starts_with(root)),
        "fixture HOME must be under a system temporary directory: {}",
        home.display()
    );
    if let Some(operator_home) = env::var_os("HOME").and_then(|p| fs::canonicalize(p).ok()) {
        assert!(
            home != operator_home && !operator_home.starts_with(&home),
            "refusing to use operator HOME"
        );
    }
    let marker = home.join(READY);
    require_local_file(&marker);
    assert_eq!(
        fs::read(&marker).expect("read reference fixture marker"),
        b"1000000\n",
        "unrecognized reference fixture marker"
    );
    let directory = home.join(".local/state/agenturm-rust");
    assert_eq!(
        directory
            .canonicalize()
            .expect("resolve fixture state directory"),
        directory,
        "fixture state directory must not be symlinked"
    );
    let db = directory.join("history.sqlite");
    require_local_file(&db);
    // SQLite and the ledger can open siblings automatically; do not let those
    // resolve to files outside the fixture either.
    for entry in fs::read_dir(&directory).expect("list fixture state directory") {
        let entry = entry.expect("read fixture state entry");
        if entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"history.sqlite")
        {
            require_local_file(&entry.path());
        }
    }
    let unit = home.join(".config/systemd/user/agenturm-collector.service");
    assert!(
        matches!(fs::symlink_metadata(&unit), Err(error) if error.kind() == io::ErrorKind::NotFound),
        "fixture must not have a managed collector unit"
    );

    Store::open_read_only(&db).expect("fixture must be ready for the live reader");
    let connection = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open fixture for observation count");
    let rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM (SELECT 1 FROM agenturm_observations LIMIT ?1)",
            [FIXTURE_ROWS + 1],
            |row| row.get(0),
        )
        .expect("count fixture observations");
    assert_eq!(rows, FIXTURE_ROWS, "expected a fresh reference fixture");
    (home, db)
}

fn require_local_file(path: &Path) {
    let metadata =
        fs::symlink_metadata(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(
        metadata.is_file() && metadata.nlink() == 1,
        "expected a regular, unlinked fixture file: {}",
        path.display()
    );
}

#[derive(Clone, Copy)]
enum Request {
    Idle,
    Busy,
    Approval,
    Clear,
    Stats,
    Quit,
}

fn run_benchmark(
    python: std::ffi::OsString,
    script: &Path,
    home: &Path,
    requests: &Sender<Request>,
    replies: &Receiver<Value>,
) -> io::Result<()> {
    let mut child = Command::new(python)
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_agenturm"))
        .arg(home)
        .env_clear()
        .env(
            "PATH",
            env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .env("HOME", home)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped Python stdin");
    let stdout = child.stdout.take().expect("piped Python stdout");
    let relay = (|| {
        for line in BufReader::new(stdout).lines() {
            let line = line?;
            let request = match line.as_str() {
                "idle" => Request::Idle,
                "busy" => Request::Busy,
                "approval" => Request::Approval,
                "clear" => Request::Clear,
                "stats" => Request::Stats,
                "quit" => Request::Quit,
                _ => {
                    return Err(io::Error::other(format!(
                        "unknown benchmark request: {line:?}"
                    )));
                }
            };
            requests.send(request).map_err(io::Error::other)?;
            let reply = replies.recv().map_err(io::Error::other)?;
            writeln!(stdin, "{reply}")?;
            stdin.flush()?;
            if matches!(request, Request::Quit) {
                return Ok(());
            }
        }
        Err(io::Error::other("benchmark exited without sending quit"))
    })();
    // On relay failure EOF lets the driver close and reap its PTY child.
    drop(stdin);
    let status = child.wait()?;
    relay?;
    if !status.success() {
        return Err(io::Error::other(format!("Python exited with {status}")));
    }
    Ok(())
}

fn run_writer(db: &Path, inbox: Receiver<Request>, outbox: Sender<Value>) {
    let mut writer = Writer {
        store: Store::open_collector(db).expect("open reference collector"),
        source: ExtensionId::parse(SOURCE).unwrap(),
        cursor: None,
        batches: 0,
    };
    writer.seed_requests(db);
    if outbox.send(Value::Null).is_err() {
        return;
    }
    let (mut next_noise, mut noise_batches) = (None::<Instant>, 0);
    let (mut pulse, mut pulse_sequence) = (None::<String>, 0_u64);
    loop {
        let request = match next_noise {
            Some(deadline) => {
                match inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(request) => request,
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        writer.commit_noise(noise_batches);
                        noise_batches += 1;
                        let next = deadline + PERIOD;
                        let now = Instant::now();
                        next_noise = Some(if next > now { next } else { now + PERIOD });
                        continue;
                    }
                }
            }
            None => match inbox.recv() {
                Ok(request) => request,
                Err(_) => break,
            },
        };
        let reply = match request {
            Request::Idle => {
                next_noise = None;
                json!({"ok": true})
            }
            Request::Busy => {
                next_noise.get_or_insert_with(|| Instant::now() + PERIOD);
                json!({"ok": true})
            }
            Request::Approval => {
                assert!(
                    pulse.is_none(),
                    "clear the previous approval before opening another"
                );
                pulse_sequence += 1;
                let id = format!("{pulse_sequence:064x}");
                let receipt_ns = writer.commit(&[writer.request(
                    PULSE,
                    PULSE_TURN,
                    &id,
                    NativeRequestKind::Approval,
                    NativeRequestState::Requested,
                )]);
                pulse = Some(id);
                json!({"receipt_ns": receipt_ns})
            }
            Request::Clear => {
                let id = pulse.take().expect("no pulse approval to clear");
                let receipt_ns = writer.commit(&[writer.request(
                    PULSE,
                    PULSE_TURN,
                    &id,
                    NativeRequestKind::Approval,
                    NativeRequestState::Closed,
                )]);
                json!({"receipt_ns": receipt_ns})
            }
            Request::Stats => json!({
                "noise_batches": noise_batches,
                "noise_observations": noise_batches * BATCH_SIZE,
            }),
            Request::Quit => json!({"ok": true}),
        };
        if outbox.send(reply).is_err() || matches!(request, Request::Quit) {
            break;
        }
    }
}

struct Writer {
    store: Store,
    source: ExtensionId,
    cursor: Option<String>,
    batches: u64,
}

impl Writer {
    fn seed_requests(&mut self, db: &Path) {
        let fixed = [
            (
                "reference-approval",
                "approval-turn",
                "Reference approval",
                'a',
                NativeRequestKind::Approval,
            ),
            (
                "reference-input",
                "input-turn",
                "Reference input",
                'b',
                NativeRequestKind::UserInput,
            ),
        ];
        let mut observations = vec![self.observation(
            PULSE,
            None,
            "pulse-owner".into(),
            ObservationKind::SessionStarted,
        )];
        for (session, turn, _, digit, kind) in fixed {
            let id = digit.to_string().repeat(64);
            observations.push(self.request(
                session,
                turn,
                &id,
                kind,
                NativeRequestState::Requested,
            ));
        }
        self.commit(&observations);

        // Task anchors must already exist. Without lifecycle/turn material the
        // pulse owner has no Home row except while its typed request is pending.
        let ledger = WorkspaceLedger::open(db).expect("open reference workspace ledger");
        for (session, title) in fixed
            .map(|(session, _, title, _, _)| (session, title))
            .into_iter()
            .chain([(PULSE, "Reference arrival")])
        {
            let anchor = WorkspaceAnchor {
                harness_id: self.source.clone(),
                session_id: session.into(),
                turn_id: None,
                worker_id: None,
            };
            ledger
                .create_task(Some(&anchor), title, "")
                .expect("label reference session");
        }
    }

    fn observation(
        &self,
        session: &str,
        turn: Option<&str>,
        event_id: String,
        kind: ObservationKind,
    ) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.turn_id = turn.map(str::to_owned);
        Observation {
            harness_id: self.source.clone(),
            event_id,
            identity,
            observed_at_unix_ns: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .try_into()
                .unwrap(),
            revision: 0,
            kind,
        }
    }

    fn request(
        &self,
        session: &str,
        turn: &str,
        id: &str,
        kind: NativeRequestKind,
        state: NativeRequestState,
    ) -> Observation {
        self.observation(
            session,
            Some(turn),
            format!("request:{id}:{}", state.as_str()),
            ObservationKind::NativeRequest(NativeRequest {
                request_id: id.into(),
                request_kind: kind,
                state,
            }),
        )
    }

    fn commit_noise(&mut self, batch: u64) {
        let observations: Vec<_> = (0..BATCH_SIZE)
            .map(|index| {
                self.observation(
                    "reference-noise",
                    None,
                    format!("noise:{batch}:{index}"),
                    ObservationKind::Activity {
                        category: "reference-noise".into(),
                    },
                )
            })
            .collect();
        self.commit(&observations);
    }

    fn commit(&mut self, observations: &[Observation]) -> u64 {
        self.batches += 1;
        let next = self.batches.to_string();
        let result = ObservationStore::commit(
            &mut self.store,
            self.source.as_str(),
            self.cursor.as_deref(),
            &next,
            observations,
        );
        let receipt = monotonic_ns();
        let result = result.expect("commit reference observations");
        assert!(!result.replay);
        assert_eq!(result.inserted, observations.len());
        self.cursor = Some(next);
        receipt
    }
}

fn monotonic_ns() -> u64 {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: stamp is a writable timespec and CLOCK_MONOTONIC is supported on Linux.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) };
    assert_eq!(status, 0, "clock_gettime: {}", io::Error::last_os_error());
    stamp.tv_sec as u64 * 1_000_000_000 + stamp.tv_nsec as u64
}
