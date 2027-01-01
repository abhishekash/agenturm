#![cfg(any(target_os = "linux", target_os = "macos"))]

//! D-028 native-terminal workflow integration checks.
//!
//! Every fixture is synthetic and lives under a disposable temporary root. The
//! real `agenturm` executable is driven through a controlling PTY (or an
//! isolated tmux server / launcher stub) so focus, resize, clipboard requests,
//! attention delivery, window handoff and terminal restoration are checked
//! without a real user home, clipboard or notification center.

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_fixtures.rs"]
mod prompt_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_pty.rs"]
mod prompt_pty;

use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
};
use agenturm_store::{Store, WorkspaceAnchor, WorkspaceGitSnapshot, WorkspaceLedger};
use serde_json::Value;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TITLE_A: &str = "Named session 支払い COPY_MARKER_028";
const TITLE_B: &str = "Quiet session 028";
const TITLE_C: &str = "Late attention 028";
const COPY_MARKER: &str = "COPY_MARKER_028";
const PROMPT_MARKER: &str = "SECOND_LINE_MARKER_028";
const PRIVATE_SENTINEL: &str = "D028_PRIVATE_SENTINEL_7c1e";
const REMOTE_TERMINAL: (&str, &str) = ("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 2");

static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos() as u64
}

struct NamedHistory {
    root: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
    database: PathBuf,
    cleanup: bool,
}

impl NamedHistory {
    fn new() -> Self {
        loop {
            let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "agenturm-d028-terminal-{}-{}-{}",
                std::process::id(),
                sequence,
                now_ns()
            ));
            match std::fs::create_dir(&root) {
                Ok(()) => {
                    let root = root.canonicalize().expect("canonicalize fixture root");
                    let home = root.join("home");
                    let workspace = root.join("project ; résumé – 日本語");
                    std::fs::create_dir_all(&home).unwrap();
                    std::fs::create_dir_all(&workspace).unwrap();
                    let workspace = workspace.canonicalize().unwrap();
                    let database = root.join("history.sqlite");
                    return Self {
                        root,
                        home,
                        workspace,
                        database,
                        cleanup: true,
                    };
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create D-028 fixture root: {error}"),
            }
        }
    }

    fn bin_dir(&self) -> PathBuf {
        let bin = self.root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        bin
    }

    fn script(&self, directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
}

impl Drop for NamedHistory {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

struct Seeder {
    store: Store,
    source: ExtensionId,
    cursor: Option<String>,
    sequence: u64,
}

impl Seeder {
    fn new(history: &NamedHistory) -> Self {
        let store = Store::open(&history.database).expect("open synthetic history");
        let source = ExtensionId::parse("harness.codex").unwrap();
        let cursor = store
            .source_cursor(source.as_str())
            .expect("read synthetic source cursor");
        Self {
            store,
            source,
            cursor,
            sequence: 0,
        }
    }

    fn commit(&mut self, tag: &str, rows: &[Observation]) {
        ObservationStore::commit(
            &mut self.store,
            self.source.as_str(),
            self.cursor.as_deref(),
            tag,
            rows,
        )
        .expect("commit synthetic observations");
        self.cursor = Some(tag.to_owned());
    }

    fn request(
        &mut self,
        session: &str,
        turn: &str,
        event: &str,
        state: &str,
        time: u64,
    ) -> Observation {
        self.sequence += 1;
        let mut identity = ObservationIdentity::session(session);
        identity.turn_id = Some(turn.to_owned());
        // Codex-shaped lifecycle/native-request companions are required for
        // desktop delivery to prove a comparable source clock. `event_position`
        // expects a decimal rollout offset immediately before the role suffix.
        let base = format!("codex:d028:{event}:{}", self.sequence);
        let lifecycle = Observation {
            harness_id: self.source.clone(),
            event_id: format!("{base}:lifecycle"),
            revision: 0,
            identity: identity.clone(),
            observed_at_unix_ns: time,
            kind: ObservationKind::Lifecycle {
                state: state.to_owned(),
                reason_code: (state == "paused").then(|| "codex_approval_request".to_owned()),
            },
        };
        let mut rows = vec![lifecycle.clone()];
        if state == "paused" {
            rows.push(Observation {
                event_id: format!("{base}:native-request"),
                kind: ObservationKind::NativeRequest(NativeRequest {
                    request_id: format!("{:064x}", self.sequence),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
                ..lifecycle
            });
        }
        let tag = format!("d028-cursor-{}", self.sequence);
        self.commit(&tag, &rows);
        rows[0].clone()
    }
}

fn label_session(history: &NamedHistory, session: &str, title: &str, time: u64) {
    let ledger = WorkspaceLedger::open(&history.database).expect("open workspace ledger");
    let task = ledger
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse("harness.codex").unwrap(),
                session_id: session.to_owned(),
                worker_id: None,
                turn_id: None,
            }),
            title,
            "",
        )
        .expect("create synthetic task label");
    ledger
        .save_task_workspace_snapshot(
            task.id,
            &WorkspaceGitSnapshot {
                repository_root: history.workspace.to_string_lossy().into_owned(),
                branch: None,
                head_commit: None,
                staged_changes: 0,
                unstaged_changes: 0,
                untracked_files: 0,
                captured_at_unix_ns: time,
            },
        )
        .expect("record synthetic workspace snapshot");
}

fn base_env<'a>(
    history: &'a NamedHistory,
    path: &'a Path,
) -> Vec<(&'static str, std::ffi::OsString)> {
    vec![
        ("HOME", history.home.as_os_str().to_os_string()),
        (
            "XDG_STATE_HOME",
            history.home.join("state").as_os_str().to_os_string(),
        ),
        (
            "XDG_CONFIG_HOME",
            history.home.join("config").as_os_str().to_os_string(),
        ),
        ("PATH", path.as_os_str().to_os_string()),
        ("LANG", "C.UTF-8".into()),
        ("TERM", "xterm-256color".into()),
        ("TMPDIR", history.root.as_os_str().to_os_string()),
        ("AGENTURM_CLASSIC_HOME", "1".into()),
    ]
}

fn isolated_command(history: &NamedHistory, path: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .args(args)
        .current_dir(&history.workspace)
        .env_clear()
        .envs(base_env(history, path));
    command
}

fn osc52_payloads(transcript: &[u8]) -> Vec<String> {
    const PREFIX: &[u8] = b"\x1b]52;c;";
    let mut payloads = Vec::new();
    let mut offset = 0;
    while let Some(found) = transcript[offset..]
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
    {
        let start = offset + found + PREFIX.len();
        let Some(end) = transcript[start..].iter().position(|byte| *byte == 0x07) else {
            break;
        };
        payloads.push(base64_decode(&transcript[start..start + end]));
        offset = start + end + 1;
    }
    payloads
}

fn base64_decode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in bytes {
        if *byte == b'=' {
            break;
        }
        let Some(index) = ALPHABET.iter().position(|candidate| candidate == byte) else {
            break;
        };
        buffer = (buffer << 6) | index as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
        }
    }
    String::from_utf8(output).expect("OSC 52 payload is UTF-8")
}

fn wait_for_copies(pty: &mut prompt_pty::Pty, expected: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let payloads = osc52_payloads(pty.transcript());
        if payloads.len() >= expected {
            return payloads;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} OSC 52 writes\n--- screen ---\n{}\n--- tail ---\n{:?}",
            pty.screen(),
            String::from_utf8_lossy(
                &pty.transcript()[pty.transcript().len().saturating_sub(1200)..]
            )
        );
        pty.settle(Duration::from_millis(20));
    }
}

fn selected_owner(screen: &str, title: &str) -> bool {
    let lines = screen.lines().collect::<Vec<_>>();
    lines.iter().enumerate().any(|(index, line)| {
        line.contains('›')
            && lines[index..lines.len().min(index + 4)]
                .iter()
                .any(|nearby| nearby.contains(title))
    })
}

fn assert_terminal_cleanup(transcript: &[u8], context: &str) {
    let last = |needle: &[u8]| {
        transcript
            .windows(needle.len())
            .rposition(|window| window == needle)
    };
    let alt_enter = last(b"\x1b[?1049h");
    let alt_leave = last(b"\x1b[?1049l");
    assert!(
        alt_enter.is_some() && alt_leave.is_some() && alt_enter < alt_leave,
        "{context}: alternate screen was not entered and left in order"
    );
    let hide = last(b"\x1b[?25l");
    let show = last(b"\x1b[?25h");
    assert!(
        hide.is_some() && show.is_some() && hide < show,
        "{context}: cursor was not hidden and restored"
    );
    let mouse_on = last(b"\x1b[?1000h");
    let mouse_off = last(b"\x1b[?1006l");
    assert!(
        mouse_on.is_some() && mouse_off.is_some() && mouse_on < mouse_off,
        "{context}: mouse capture was not enabled and disabled"
    );
}

fn runtime_pi() -> Option<(PathBuf, PathBuf)> {
    let host = std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST")?;
    let adapter = std::env::var_os("AGENTURM_RUNTIME_PI_ADAPTER")?;
    if host.is_empty() || adapter.is_empty() {
        return None;
    }
    let host = PathBuf::from(host);
    let adapter = PathBuf::from(adapter);
    if host.is_absolute() && adapter.is_absolute() && host.is_file() && adapter.is_file() {
        Some((host, adapter))
    } else {
        None
    }
}

fn run_collect(history: &NamedHistory, config: &Path, database: &Path) -> Output {
    isolated_command(
        history,
        Path::new("/usr/bin:/bin:/usr/sbin:/sbin"),
        &[
            "collect",
            "--config",
            config.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ],
    )
    .output()
    .expect("run isolated collect")
}

#[test]
fn pty_named_session_prompt_focus_copy_attention_resize_and_cleanup() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-named",
        "turn-named",
        "named-paused",
        "paused",
        started,
    );
    label_session(&history, "d028-named", TITLE_A, started);
    let quiet_at = started + 1;
    seeder.request(
        "d028-quiet",
        "turn-quiet",
        "quiet-running",
        "running",
        quiet_at,
    );
    label_session(&history, "d028-quiet", TITLE_B, quiet_at);
    drop(seeder);

    let database = history.database.to_str().unwrap();
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &history.home,
        &["cockpit", "--db", database],
        &[
            REMOTE_TERMINAL,
            (
                "XDG_STATE_HOME",
                history.home.join("state").to_str().unwrap(),
            ),
            (
                "XDG_CONFIG_HOME",
                history.home.join("config").to_str().unwrap(),
            ),
            ("TMPDIR", history.root.to_str().unwrap()),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        132,
        38,
    );
    let home = pty.wait(&["command center", COPY_MARKER, TITLE_B], &[]);
    assert!(
        home.contains("Approval") || home.contains("Needs you"),
        "{home}"
    );
    assert!(!home.contains(PRIVATE_SENTINEL), "{home}");
    assert!(
        pty.termios_is_raw() && !pty.termios_matches_baseline(),
        "cockpit must enter raw mode while running"
    );

    // Select the exact named owner and copy the selected public loaded view.
    pty.key("/");
    pty.key(COPY_MARKER);
    pty.key("\r");
    let filtered = pty.wait(&["1 shown", COPY_MARKER], &[TITLE_B, "Backspace edit"]);
    assert!(selected_owner(&filtered, COPY_MARKER), "{filtered}");
    pty.key("c");
    let copy_screen = pty.wait(&["Clipboard request sent"], &[]);
    assert!(
        copy_screen.contains("terminal permission/support required"),
        "{copy_screen}"
    );
    let payloads = wait_for_copies(&mut pty, 1);
    assert_eq!(
        payloads.len(),
        1,
        "one explicit copy queues one OSC 52 write"
    );
    assert!(payloads[0].contains(COPY_MARKER), "{}", payloads[0]);
    assert!(payloads[0].contains("Loaded metadata view; not an evidence receipt."));
    pty.settle(Duration::from_millis(150));
    assert_eq!(
        osc52_payloads(pty.transcript()).len(),
        1,
        "a single copy action must not double-deliver"
    );
    pty.key("\x1b");
    pty.wait(&[COPY_MARKER, TITLE_B], &["1 shown"]);

    // Open the named owner, verify the inspector, and restore focus with Esc.
    pty.key("\r");
    let inspector = pty.wait(&[COPY_MARKER, "Outstanding risk"], &[]);
    assert!(!inspector.contains(TITLE_B), "{inspector}");
    pty.key("\x1b");
    pty.wait(&["command center", COPY_MARKER], &[]);
    if !pty.screen().contains(TITLE_B) {
        pty.key("\x1b");
    }
    pty.wait(&["command center", COPY_MARKER, TITLE_B], &[]);

    // Narrow, unsupported, and large windows keep state and navigation usable.
    // At the 60x18 minimum the command center intentionally clips the long
    // task title, so wait for the redrawn narrow frame rather than the full
    // wide title.
    pty.resize(60, 18);
    let narrow = pty.wait(&["Named session"], &[COPY_MARKER, "Terminal too small"]);
    assert!(
        narrow.contains("COPY_MARKER…")
            && (narrow.contains("Approval") || narrow.contains("Needs you")),
        "{narrow}"
    );
    pty.resize(42, 10);
    let tiny = pty.wait(&["Terminal too small"], &[]);
    assert!(tiny.contains("60×18"), "{tiny}");
    pty.resize(140, 40);
    pty.wait(&["command center", COPY_MARKER, TITLE_B], &[]);
    pty.key("/");
    pty.key(TITLE_B);
    pty.key("\r");
    pty.wait(&["1 shown", TITLE_B], &[COPY_MARKER, "Backspace edit"]);
    pty.key("\x1b");
    pty.wait(&[COPY_MARKER, TITLE_B], &["1 shown"]);

    // A new attention request committed while the cockpit is open appears.
    let mut seeder = Seeder::new(&history);
    let late_at = now_ns();
    seeder.request("d028-late", "turn-late", "late-paused", "paused", late_at);
    label_session(&history, "d028-late", TITLE_C, late_at);
    let updated = pty.wait_for(&[TITLE_C], &[], Duration::from_secs(10));
    assert!(updated.contains(TITLE_C), "{updated}");
    pty.key("/");
    pty.key(TITLE_C);
    pty.key("\r");
    let owner = pty.wait(
        &["1 shown", TITLE_C, "Approval"],
        &[COPY_MARKER, "Backspace edit"],
    );
    assert!(owner.contains(TITLE_C), "{owner}");
    pty.key("\x1b");
    pty.wait(&["command center", TITLE_C], &["1 shown"]);

    // Rapid resize and clean exit restore every terminal mode and leave no child.
    for (width, height) in [(60, 18), (140, 40), (70, 20), (132, 38)] {
        pty.resize(width, height);
        std::thread::sleep(Duration::from_millis(5));
    }
    pty.settle(Duration::from_millis(100));
    pty.key("q");
    let status = pty.wait_exit(Duration::from_secs(8)).unwrap_or_else(|| {
        panic!(
            "cockpit exits after q\n--- screen ---\n{}\n--- tail ---\n{:?}",
            pty.screen(),
            String::from_utf8_lossy(
                &pty.transcript()[pty.transcript().len().saturating_sub(1200)..]
            )
        )
    });
    assert!(status.success(), "cockpit exit status: {status:?}");
    assert!(
        pty.termios_matches_baseline(),
        "cockpit must restore the terminal line discipline after exit"
    );
    assert!(
        !pty.process_group_exists(),
        "no child process may outlive the cockpit"
    );
    assert_terminal_cleanup(pty.transcript(), "named session workflow");
    let transcript = String::from_utf8_lossy(pty.transcript());
    assert!(!transcript.contains(PRIVATE_SENTINEL));
}

#[test]
fn pty_prompt_list_open_dismiss_unicode_multiline_copy_and_resize_navigation() {
    let Some((plugin_host, pi_adapter)) = runtime_pi() else {
        eprintln!(
            "skipping prompt-list PTY workflow: set AGENTURM_RUNTIME_PLUGIN_HOST and \
             AGENTURM_RUNTIME_PI_ADAPTER to absolute built binaries"
        );
        return;
    };
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    let unicode_prompt =
        format!("Synthetic multiline prompt 支払い e\u{301} 👩‍💻\n{PROMPT_MARKER}\nthird line");
    prompt_fixtures::append_later_user_prompt(&fixture, "pi", &unicode_prompt);
    let (config, database) = fixture.write_collection_config("pi", &plugin_host, &pi_adapter);
    let output = run_collect(&fixture_home(&fixture), &config, &database);
    assert!(
        output.status.success(),
        "collect failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("ACK sent=true"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let started = now_ns();
    label_session_for(&database, &fixture.workspace(), TITLE_A, started);

    let home = fixture.home();
    let config = config.to_str().unwrap();
    let database_arg = database.to_str().unwrap();
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", database_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config),
            REMOTE_TERMINAL,
            ("XDG_STATE_HOME", home.join("state").to_str().unwrap()),
            ("XDG_CONFIG_HOME", home.join("config").to_str().unwrap()),
            ("TMPDIR", fixture.root().to_str().unwrap()),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        132,
        38,
    );
    pty.wait(&["command center", COPY_MARKER], &[]);

    // Open the session inspector, focus the Prompts list, and verify narrow
    // compact focus returns to the wide navigator after resize.
    pty.key("\r");
    pty.wait(&["Overview", "Prompts", "Outstanding risk"], &[]);
    pty.key("\x1b[C");
    let list = pty.wait(&["Requests", "Enter to read this prompt."], &[]);
    assert!(list.contains("2026-") || list.contains("Prompt"), "{list}");
    pty.resize(80, 24);
    pty.wait(&["Request · "], &[]);
    pty.resize(132, 38);
    pty.wait(&["Requests", "Enter to read this prompt."], &[]);

    // Open the multiline Unicode prompt, resize, and navigate [ / ] while
    // keeping the exact selected request and excluding assistant/tool rows.
    pty.key("\r");
    let reader = pty.wait(
        &["Synthetic multiline prompt", PROMPT_MARKER],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    assert!(
        reader.contains("支払い") || reader.contains("e\u{301}") || reader.contains("👩‍💻"),
        "{reader}"
    );
    pty.resize(80, 24);
    pty.wait(
        &["Synthetic multiline prompt", PROMPT_MARKER],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("[");
    pty.wait(
        &[macos_fixtures::PI_PROMPT],
        &[
            PROMPT_MARKER,
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.resize(140, 40);
    pty.wait(&[macos_fixtures::PI_PROMPT], &[PROMPT_MARKER]);
    pty.key("]");
    pty.wait(
        &["Synthetic multiline prompt", PROMPT_MARKER],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(
        &["Enter to read this prompt."],
        &[PROMPT_MARKER, macos_fixtures::PI_PROMPT],
    );
    pty.key("\x1b");
    pty.wait(&[COPY_MARKER, "Prompts"], &[PROMPT_MARKER]);
    pty.key("\x1b");
    pty.wait(
        &["command center", COPY_MARKER],
        &[PROMPT_MARKER, macos_fixtures::PI_PROMPT],
    );

    // Direct P opens the reader from the command center and Esc restores focus.
    pty.key("P");
    pty.wait(
        &["Synthetic multiline prompt", PROMPT_MARKER],
        &[
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("\x1b");
    pty.wait(
        &["command center", COPY_MARKER],
        &[PROMPT_MARKER, macos_fixtures::PI_PROMPT],
    );

    // Copy the selected public marker once through the terminal fallback.
    pty.key("c");
    pty.wait(&["Clipboard request sent"], &[]);
    let payloads = wait_for_copies(&mut pty, 1);
    assert_eq!(payloads.len(), 1);
    assert!(payloads[0].contains(COPY_MARKER), "{}", payloads[0]);
    pty.settle(Duration::from_millis(150));
    assert_eq!(osc52_payloads(pty.transcript()).len(), 1);

    // Rapid open/dismiss and resize must not leave stale private text or focus.
    for _ in 0..2 {
        pty.key("P");
        pty.settle(Duration::from_millis(30));
        pty.key("\x1b");
        pty.settle(Duration::from_millis(20));
        pty.key("\x1b");
        pty.settle(Duration::from_millis(20));
        pty.resize(100, 28);
        pty.resize(132, 38);
        pty.settle(Duration::from_millis(20));
    }
    pty.wait(
        &["command center", COPY_MARKER],
        &[
            PROMPT_MARKER,
            macos_fixtures::PI_PROMPT,
            prompt_fixtures::PI_ASSISTANT_SENTINEL,
            prompt_fixtures::PI_TOOL_SENTINEL,
        ],
    );
    pty.key("?");
    let help = pty.wait(&["Help · Command center"], &[]);
    assert!(help.contains("COLLECTION STATUS"), "{help}");
    pty.key("\x1b");
    pty.wait(&["command center", COPY_MARKER], &["Help · Command center"]);
    assert!(!pty.transcript_contains(prompt_fixtures::PI_ASSISTANT_SENTINEL));
    assert!(!pty.transcript_contains(prompt_fixtures::PI_TOOL_SENTINEL));

    pty.key("q");
    let status = pty
        .wait_exit(Duration::from_secs(8))
        .expect("prompt workflow exits after q");
    assert!(status.success(), "{status:?}");
    assert!(pty.termios_matches_baseline());
    assert!(!pty.process_group_exists());
    assert_terminal_cleanup(pty.transcript(), "prompt workflow");
}

#[test]
fn attention_desktop_delivers_once_and_reports_degraded_permission_without_leaks() {
    let history = NamedHistory::new();
    let bin = history.bin_dir();
    let log = history.root.join("notification-calls");
    let script = if cfg!(target_os = "macos") {
        r#"#!/bin/sh
printf '%s\000' "$@" >> "$AGENTURM_TEST_NOTIFICATION_LOG"
if [ "$AGENTURM_TEST_NOTIFY_MODE" = "deny" ]; then
  printf 'execution error: Notifications are not allowed. (-1743)\n' >&2
  exit 1
fi
exit 0
"#
    } else {
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$AGENTURM_TEST_NOTIFICATION_LOG"
if [ "$AGENTURM_TEST_NOTIFY_MODE" = "deny" ]; then
  exit 1
fi
exit 0
"#
    };
    #[cfg(target_os = "linux")]
    let notifier_name = "notify-send";
    #[cfg(target_os = "macos")]
    let notifier_name = "osascript";
    history.script(&bin, notifier_name, script);

    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        PRIVATE_SENTINEL,
        "turn-private-1",
        "private-lifecycle-1",
        "paused",
        started,
    );
    label_session(&history, PRIVATE_SENTINEL, PRIVATE_SENTINEL, started);
    let poll = |mode: &str, path: &Path| -> Value {
        let output = isolated_command(
            &history,
            path,
            &[
                "attention",
                "watch",
                "--once",
                "--desktop",
                "--db",
                history.database.to_str().unwrap(),
            ],
        )
        .env("AGENTURM_TEST_NOTIFICATION_LOG", &log)
        .env("AGENTURM_TEST_NOTIFY_MODE", mode)
        .output()
        .unwrap();
        assert!(
            output.status.success(),
            "attention poll failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let calls = || -> usize {
        if !log.exists() {
            return 0;
        }
        let bytes = std::fs::read(&log).unwrap();
        if cfg!(target_os = "macos") {
            bytes
                .split(|byte| *byte == 0)
                .filter(|field| !field.is_empty())
                .count()
                / 4
        } else {
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter(|line| !line.is_empty())
                .count()
        }
    };

    // The pre-existing request establishes the silent baseline; the same
    // snapshot check used by attention CLI status must report complete history.
    let status = isolated_command(
        &history,
        &bin,
        &[
            "attention",
            "watch",
            "--once",
            "--db",
            history.database.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(status.status.success());
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["partial"], false, "{status}");
    let baseline = poll("ok", &bin);
    assert!(baseline["desktop_delivery"].is_null(), "{baseline}");
    assert_eq!(calls(), 0);

    std::thread::sleep(Duration::from_millis(2));
    let fresh = now_ns();
    seeder.request(
        PRIVATE_SENTINEL,
        "turn-private-2",
        "private-lifecycle-2",
        "paused",
        fresh,
    );
    let delivered = poll("ok", &bin);
    assert_eq!(delivered["desktop_delivery"], "delivered", "{delivered}");
    assert!(poll("ok", &bin)["desktop_delivery"].is_null());
    assert_eq!(calls(), 1, "one request produces exactly one notification");
    let raw = std::fs::read(&log).unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(!text.contains(PRIVATE_SENTINEL));
    if cfg!(target_os = "macos") {
        let fields = raw
            .split(|byte| *byte == 0)
            .filter(|field| !field.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(fields.len(), 4);
        assert_eq!(String::from_utf8_lossy(fields[0]), "-e");
        assert!(String::from_utf8_lossy(fields[1]).contains("display notification"));
        assert_eq!(String::from_utf8_lossy(fields[2]), "Agenturm attention");
        assert_eq!(
            String::from_utf8_lossy(fields[3]),
            "Approval requested. Open Agenturm to inspect and respond in the agent terminal."
        );
    } else {
        assert_eq!(
            text.trim_end(),
            "--app-name=Agenturm -- Agenturm attention Approval requested. Open Agenturm to inspect and respond in the agent terminal."
        );
    }

    std::thread::sleep(Duration::from_millis(2));
    let denied_at = now_ns();
    seeder.request(
        PRIVATE_SENTINEL,
        "turn-private-3",
        "private-lifecycle-3",
        "paused",
        denied_at,
    );
    let denied = poll("deny", &bin);
    let expected = if cfg!(target_os = "macos") {
        "unavailable"
    } else {
        "failed"
    };
    assert_eq!(denied["desktop_delivery"], expected, "{denied}");
    assert!(poll("ok", &bin)["desktop_delivery"].is_null());
    assert_eq!(calls(), 2);
    let status = isolated_command(
        &history,
        &bin,
        &[
            "attention",
            "status",
            "--db",
            history.database.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(status.status.success());
    let snapshot: Value = serde_json::from_slice(&status.stdout).unwrap();
    let pending = snapshot["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["event_id"] == "codex:d028:private-lifecycle-3:3:lifecycle")
        .expect("degraded notification leaves the request pending");
    assert_eq!(pending["seen"], false);

    // An empty PATH is the headless/no-notifier backend; no false success.
    std::thread::sleep(Duration::from_millis(2));
    let headless_at = now_ns();
    seeder.request(
        PRIVATE_SENTINEL,
        "turn-private-4",
        "private-lifecycle-4",
        "paused",
        headless_at,
    );
    let empty = history.root.join("empty-path");
    std::fs::create_dir(&empty).unwrap();
    let unavailable = poll("ok", &empty);
    assert_eq!(
        unavailable["desktop_delivery"], "unavailable",
        "{unavailable}"
    );
    assert_eq!(calls(), 2, "missing notifier must not report a delivery");
}

#[test]
fn headless_new_window_reports_recoverable_unavailable_without_private_content() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-headless",
        "turn-headless",
        "headless",
        "paused",
        started,
    );
    label_session(&history, "d028-headless", TITLE_A, started);
    drop(seeder);
    let empty = history.root.join("empty-path");
    std::fs::create_dir(&empty).unwrap();
    let output = isolated_command(
        &history,
        &empty,
        &[
            "cockpit",
            "--new-window",
            "--db",
            history.database.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("No supported terminal launcher"),
        "{stderr}"
    );
    assert!(stderr.contains("current terminal"), "{stderr}");
    assert!(stderr.contains("--once"), "{stderr}");
    assert!(!stderr.contains(TITLE_A) && !stderr.contains(PRIVATE_SENTINEL));
}

#[test]
fn tmux_new_window_opens_exactly_one_named_cockpit_window() {
    let Some(tmux) = find_tmux() else {
        eprintln!("skipping tmux window workflow: tmux is not installed");
        return;
    };
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request("d028-tmux", "turn-tmux", "tmux-paused", "paused", started);
    label_session(&history, "d028-tmux", TITLE_A, started);
    drop(seeder);
    let bin = history.bin_dir();
    std::os::unix::fs::symlink(&tmux, bin.join("tmux")).unwrap();
    let tmux_socket = ShortTmuxSocket::new();
    let socket = tmux_socket.socket.as_path();
    let start = tmux_command(
        &tmux,
        socket,
        &history.root,
        &[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "agenturm",
            "-x",
            "80",
            "-y",
            "24",
        ],
    );
    assert!(
        start.status.success(),
        "tmux start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    let _server = TmuxServer {
        tmux: tmux.clone(),
        socket: socket.to_path_buf(),
        home: history.root.clone(),
    };
    assert!(
        tmux_command(
            &tmux,
            socket,
            &history.root,
            &["set-option", "-g", "remain-on-exit", "on",]
        )
        .status
        .success()
    );
    let pid = tmux_text(
        &tmux,
        socket,
        &history.root,
        &["display-message", "-p", "-t", "agenturm", "#{pid}"],
    );
    let session = tmux_text(
        &tmux,
        socket,
        &history.root,
        &["display-message", "-p", "-t", "agenturm", "#{session_id}"],
    );
    let session = session.trim().trim_start_matches('$').to_owned();
    assert!(session.chars().all(|character| character.is_ascii_digit()));
    let tmux_env = format!("{}, {}, {}", socket.display(), pid.trim(), session);
    let tmux_env = tmux_env.replace(", ", ",");

    let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "cockpit",
            "--new-window",
            "--db",
            history.database.to_str().unwrap(),
        ])
        .current_dir(&history.workspace)
        .env_clear()
        .envs(base_env(&history, &bin))
        .env("TMUX", &tmux_env)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let captured = loop {
        let listing = tmux_text(
            &tmux,
            socket,
            &history.root,
            &["list-windows", "-t", "agenturm", "-F", "#{window_name}"],
        );
        if listing.lines().filter(|line| *line == "Agenturm").count() == 1 {
            let pane = tmux_command(
                &tmux,
                socket,
                &history.root,
                &["capture-pane", "-p", "-S", "-", "-t", "agenturm:Agenturm"],
            );
            let text = String::from_utf8_lossy(&pane.stdout).into_owned();
            if text.contains(COPY_MARKER) {
                break text;
            }
        }
        assert!(
            Instant::now() < deadline,
            "tmux window did not show the named session: {listing}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(captured.contains(COPY_MARKER), "{captured}");
    assert!(
        captured.contains("Approval") || captured.contains("Needs you"),
        "{captured}"
    );
    let listing = tmux_text(
        &tmux,
        socket,
        &history.root,
        &["list-windows", "-t", "agenturm", "-F", "#{window_name}"],
    );
    assert_eq!(
        listing.lines().filter(|line| *line == "Agenturm").count(),
        1,
        "{listing}"
    );
    tmux_command(
        &tmux,
        socket,
        &history.root,
        &["send-keys", "-t", "agenturm:Agenturm", "q"],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let listing = tmux_text(
            &tmux,
            socket,
            &history.root,
            &[
                "list-windows",
                "-t",
                "agenturm",
                "-F",
                "#{window_name}|#{pane_dead}",
            ],
        );
        if listing.lines().any(|line| line == "Agenturm|1") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "tmux cockpit did not exit: {listing}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let pane = tmux_command(
        &tmux,
        socket,
        &history.root,
        &["capture-pane", "-p", "-S", "-", "-t", "agenturm:Agenturm"],
    );
    let text = String::from_utf8_lossy(&pane.stdout);
    assert!(!text.contains("cockpit failed"), "{text}");
}

#[test]
fn v2_g07_terminal_restores_pty_for_q_ctrl_c_and_external_signals() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "g07-terminal",
        "turn-g07",
        "g07-terminal",
        "running",
        started,
    );
    label_session(&history, "g07-terminal", TITLE_A, started);
    drop(seeder);

    let launch = || {
        prompt_pty::Pty::launch(
            env!("CARGO_BIN_EXE_agenturm"),
            &history.home,
            &["cockpit", "--db", history.database.to_str().unwrap()],
            &[
                (
                    "XDG_STATE_HOME",
                    history.home.join("state").to_str().unwrap(),
                ),
                (
                    "XDG_CONFIG_HOME",
                    history.home.join("config").to_str().unwrap(),
                ),
                ("TMPDIR", history.root.to_str().unwrap()),
                ("AGENTURM_CLASSIC_HOME", "1"),
            ],
            100,
            28,
        )
    };

    let mut pty = launch();
    pty.wait(&["command center", COPY_MARKER], &[]);
    assert!(pty.termios_is_raw(), "q: application entered raw mode");
    pty.key("q");
    let status = pty
        .wait_exit(Duration::from_secs(8))
        .expect("q: cockpit exits after the input key");
    assert!(status.success(), "q: unexpected exit status: {status:?}");
    assert!(
        pty.termios_matches_baseline(),
        "q: terminal settings restored"
    );
    assert!(
        !pty.process_group_exists(),
        "q: no child process group remains"
    );
    let transcript = pty.transcript();
    let enter = transcript
        .windows(b"\x1b[?1049h".len())
        .rposition(|window| window == b"\x1b[?1049h");
    let leave = transcript
        .windows(b"\x1b[?1049l".len())
        .rposition(|window| window == b"\x1b[?1049l");
    assert!(
        leave.is_some_and(|leave| enter.is_some_and(|enter| enter < leave)),
        "q: alternate screen is left after entry"
    );
    drop(pty);

    // Search is text-entry focus, where Ctrl-C means interrupt rather than
    // copying the selected public evidence row.
    let mut pty = launch();
    pty.wait(&["command center", COPY_MARKER], &[]);
    assert!(pty.termios_is_raw(), "Ctrl-C: application entered raw mode");
    pty.key("/");
    pty.wait_for(&["Search sessions"], &[], Duration::from_secs(5));
    pty.key("\x03");
    let status = pty
        .wait_exit(Duration::from_secs(8))
        .expect("Ctrl-C: cockpit exits after the PTY interrupt");
    assert!(
        status.success(),
        "Ctrl-C: unexpected exit status: {status:?}"
    );
    assert!(
        pty.termios_matches_baseline(),
        "Ctrl-C: terminal settings restored"
    );
    assert!(
        !pty.process_group_exists(),
        "Ctrl-C: no child process group remains"
    );
    let transcript = pty.transcript();
    let enter = transcript
        .windows(b"\x1b[?1049h".len())
        .rposition(|window| window == b"\x1b[?1049h");
    let leave = transcript
        .windows(b"\x1b[?1049l".len())
        .rposition(|window| window == b"\x1b[?1049l");
    assert!(
        leave.is_some_and(|leave| enter.is_some_and(|enter| enter < leave)),
        "Ctrl-C: alternate screen is left after entry"
    );
    drop(pty);

    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut pty = launch();
        pty.wait(&["command center", COPY_MARKER], &[]);
        assert!(
            pty.termios_is_raw(),
            "signal {signal}: application entered raw mode"
        );
        assert!(
            pty.signal(signal),
            "signal {signal} reaches cockpit process group"
        );
        let status = pty
            .wait_exit(Duration::from_secs(8))
            .unwrap_or_else(|| panic!("signal {signal}: cockpit exits"));
        assert!(
            status.code().is_none() || status.code() == Some(128 + signal),
            "signal {signal}: unexpected exit status: {status:?}"
        );
        assert!(
            pty.termios_matches_baseline(),
            "signal {signal}: terminal settings restored"
        );
        assert!(
            !pty.process_group_exists(),
            "signal {signal}: no child process group remains"
        );
        let transcript = pty.transcript();
        let enter = transcript
            .windows(b"\x1b[?1049h".len())
            .rposition(|window| window == b"\x1b[?1049h");
        let leave = transcript
            .windows(b"\x1b[?1049l".len())
            .rposition(|window| window == b"\x1b[?1049l");
        assert!(
            leave.is_some_and(|leave| enter.is_some_and(|enter| enter < leave)),
            "signal {signal}: alternate screen is left after entry"
        );
    }
}

#[test]
fn pty_interrupt_during_launch_restores_terminal_and_reaps_child() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-interrupt",
        "turn-interrupt",
        "interrupt",
        "running",
        started,
    );
    label_session(&history, "d028-interrupt", TITLE_A, started);
    drop(seeder);
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &history.home,
        &["cockpit", "--db", history.database.to_str().unwrap()],
        &[
            (
                "XDG_STATE_HOME",
                history.home.join("state").to_str().unwrap(),
            ),
            (
                "XDG_CONFIG_HOME",
                history.home.join("config").to_str().unwrap(),
            ),
            ("TMPDIR", history.root.to_str().unwrap()),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        100,
        28,
    );
    // Ctrl-C during startup: before raw mode it is SIGINT; after raw mode it
    // is the cockpit's normal interrupt key. Either path must restore cleanly.
    pty.key("\x03");
    let status = pty
        .wait_exit(Duration::from_secs(8))
        .expect("cockpit exits after interrupt during launch");
    assert!(
        status.success() || status.code() == Some(130) || status.code().is_none(),
        "unexpected interrupt exit status: {status:?}"
    );
    assert!(
        pty.termios_matches_baseline(),
        "interrupt during launch must restore terminal settings"
    );
    assert!(
        !pty.process_group_exists(),
        "interrupt during launch must leave no child process group"
    );
    let transcript = pty.transcript();
    let alt_enter = transcript
        .windows(b"\x1b[?1049h".len())
        .rposition(|window| window == b"\x1b[?1049h");
    let alt_leave = transcript
        .windows(b"\x1b[?1049l".len())
        .rposition(|window| window == b"\x1b[?1049l");
    if alt_enter.is_some() {
        assert!(
            alt_leave.is_some_and(|leave| alt_enter < Some(leave)),
            "an entered alternate screen must be left on interrupt"
        );
    }
}

#[test]
fn external_signal_during_cockpit_restores_terminal_and_reaps_child() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request("d028-signal", "turn-signal", "signal", "running", started);
    label_session(&history, "d028-signal", TITLE_A, started);
    drop(seeder);
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut pty = prompt_pty::Pty::launch(
            env!("CARGO_BIN_EXE_agenturm"),
            &history.home,
            &["cockpit", "--db", history.database.to_str().unwrap()],
            &[
                (
                    "XDG_STATE_HOME",
                    history.home.join("state").to_str().unwrap(),
                ),
                (
                    "XDG_CONFIG_HOME",
                    history.home.join("config").to_str().unwrap(),
                ),
                ("TMPDIR", history.root.to_str().unwrap()),
                ("AGENTURM_CLASSIC_HOME", "1"),
            ],
            100,
            28,
        );
        pty.wait(&["command center", COPY_MARKER], &[]);
        assert!(pty.termios_is_raw());
        assert!(pty.signal(signal));
        let status = pty
            .wait_exit(Duration::from_secs(5))
            .expect("external signal terminates cockpit");
        assert!(
            status.code().is_none() || status.code() == Some(128 + signal),
            "signal {signal} should terminate the cockpit: {status:?}"
        );
        assert!(
            pty.termios_matches_baseline(),
            "signal {signal}: terminal settings must be restored"
        );
        assert!(!pty.process_group_exists());
        let transcript = pty.transcript();
        let enter = transcript
            .windows(b"\x1b[?1049h".len())
            .rposition(|window| window == b"\x1b[?1049h");
        let leave = transcript
            .windows(b"\x1b[?1049l".len())
            .rposition(|window| window == b"\x1b[?1049l");
        assert!(
            leave.is_some_and(|leave| enter.is_some_and(|enter| enter < leave)),
            "signal {signal}: alternate screen must be left"
        );
    }
}

fn fixture_home(fixture: &macos_fixtures::FixtureRoot) -> NamedHistory {
    // The collect helper only needs HOME and the fixture root; construct a
    // lightweight view without taking ownership of the fixture.
    NamedHistory {
        root: fixture.root().to_path_buf(),
        home: fixture.home(),
        workspace: fixture.workspace(),
        database: fixture.history_db(),
        cleanup: false,
    }
}

fn label_session_for(database: &Path, workspace: &Path, title: &str, time: u64) {
    let ledger = WorkspaceLedger::open(database).expect("open fixture ledger");
    let task = ledger
        .create_task(
            Some(&WorkspaceAnchor {
                harness_id: ExtensionId::parse("harness.pi").unwrap(),
                session_id: macos_fixtures::PI_SESSION.to_owned(),
                worker_id: None,
                turn_id: None,
            }),
            title,
            "",
        )
        .expect("create fixture task label");
    ledger
        .save_task_workspace_snapshot(
            task.id,
            &WorkspaceGitSnapshot {
                repository_root: workspace.to_string_lossy().into_owned(),
                branch: None,
                head_commit: None,
                staged_changes: 0,
                unstaged_changes: 0,
                untracked_files: 0,
                captured_at_unix_ns: time,
            },
        )
        .expect("record fixture workspace snapshot");
}

fn json_byte_array(value: &Value) -> Vec<u8> {
    value
        .as_array()
        .expect("byte array")
        .iter()
        .map(|value| u8::try_from(value.as_u64().expect("byte value")).expect("u8 byte"))
        .collect()
}

fn decode_hex(encoded: &str) -> Vec<u8> {
    assert_eq!(encoded.len() % 2, 0);
    (0..encoded.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&encoded[index..index + 2], 16).expect("hex byte"))
        .collect()
}

#[allow(dead_code)]
fn mac_launcher_handoff_round_trip(history: &NamedHistory) {
    let bin = history.bin_dir();
    let capture = history.root.join("window-capture");
    let script = r#"#!/bin/sh
printf '%s\000' "$@" > "$AGENTURM_TEST_WINDOW_CAPTURE"
exit 0
"#;
    history.script(&bin, "osascript", script);
    let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "cockpit",
            "--new-window",
            "--db",
            history.database.to_str().unwrap(),
        ])
        .current_dir(&history.workspace)
        .env_clear()
        .envs(base_env(history, &bin))
        .env("AGENTURM_TEST_WINDOW_CAPTURE", &capture)
        .env("AGENTURM_TEST_WINDOW_SECRET", PRIVATE_SENTINEL)
        .env("OPENAI_API_KEY", PRIVATE_SENTINEL)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = std::fs::read(&capture).unwrap();
    let captured = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8(field.to_vec()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(captured.len(), 5, "{captured:?}");
    assert_eq!(captured[0], "-e");
    assert!(
        captured[1].contains("tell application \"Terminal\""),
        "{}",
        captured[1]
    );
    assert_eq!(
        PathBuf::from(&captured[2]),
        std::fs::canonicalize(env!("CARGO_BIN_EXE_agenturm")).unwrap()
    );
    assert_eq!(captured[3], "__cockpit-window");
    assert!(
        !captured
            .iter()
            .any(|argument| argument.contains(PRIVATE_SENTINEL))
    );
    let handoff: Value = serde_json::from_slice(&decode_hex(&captured[4])).unwrap();
    let arguments = handoff["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| String::from_utf8(json_byte_array(value)).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        arguments,
        vec![
            "cockpit".to_owned(),
            "--db".to_owned(),
            history.database.to_str().unwrap().to_owned()
        ]
    );
    assert_eq!(
        PathBuf::from(String::from_utf8(json_byte_array(&handoff["directory"])).unwrap()),
        history.workspace
    );
    let serialized = serde_json::to_string(&handoff).unwrap();
    assert!(!serialized.contains(PRIVATE_SENTINEL));

    // Execute the exact structured handoff in a fresh PTY and verify it opens
    // the named synthetic session, then exits cleanly.
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &history.home,
        &["__cockpit-window", &captured[4]],
        &[
            (
                "XDG_STATE_HOME",
                history.home.join("state").to_str().unwrap(),
            ),
            (
                "XDG_CONFIG_HOME",
                history.home.join("config").to_str().unwrap(),
            ),
            ("TMPDIR", history.root.to_str().unwrap()),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        100,
        28,
    );
    pty.wait(&["command center", COPY_MARKER], &[]);
    pty.key("q");
    let status = pty
        .wait_exit(Duration::from_secs(8))
        .expect("resumed handoff cockpit exits after q");
    assert!(status.success(), "{status:?}");
    assert!(pty.termios_matches_baseline());
    assert!(!pty.process_group_exists());
    assert_terminal_cleanup(pty.transcript(), "macOS launcher handoff");
}

#[cfg(target_os = "macos")]
#[test]
fn mac_launcher_handoff_reopens_exact_named_session_in_pty() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-launcher",
        "turn-launcher",
        "launcher-paused",
        "paused",
        started,
    );
    label_session(&history, "d028-launcher", TITLE_A, started);
    drop(seeder);
    mac_launcher_handoff_round_trip(&history);
}

#[allow(dead_code)]
fn mac_iterm_fallback_round_trip(history: &NamedHistory) {
    let bin = history.bin_dir();
    let capture = history.root.join("window-capture");
    let log = history.root.join("launcher-scripts");
    let script = r#"#!/bin/sh
printf '%s\000' "$2" >> "$AGENTURM_TEST_LAUNCH_LOG"
printf '%s\000' "$@" > "$AGENTURM_TEST_WINDOW_CAPTURE"
case "$2" in
  *com.googlecode.iterm2*) exit 1 ;;
esac
exit 0
"#;
    history.script(&bin, "osascript", script);
    let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "cockpit",
            "--new-window",
            "--db",
            history.database.to_str().unwrap(),
        ])
        .current_dir(&history.workspace)
        .env_clear()
        .envs(base_env(history, &bin))
        .env("TERM_PROGRAM", "iTerm.app")
        .env("AGENTURM_TEST_WINDOW_CAPTURE", &capture)
        .env("AGENTURM_TEST_LAUNCH_LOG", &log)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = std::fs::read(&log)
        .unwrap()
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8(field.to_vec()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains("com.googlecode.iterm2"), "{}", calls[0]);
    assert!(
        calls[1].contains("tell application \"Terminal\""),
        "{}",
        calls[1]
    );
    let raw = std::fs::read(&capture).unwrap();
    let captured = raw
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8(field.to_vec()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(captured.len(), 5, "{captured:?}");
    assert_eq!(captured[3], "__cockpit-window");
    let handoff: Value = serde_json::from_slice(&decode_hex(&captured[4])).unwrap();
    let arguments = handoff["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| String::from_utf8(json_byte_array(value)).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(arguments[2], history.database.to_str().unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn mac_iterm_fallback_preserves_named_session_handoff() {
    let history = NamedHistory::new();
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-iterm",
        "turn-iterm",
        "iterm-paused",
        "paused",
        started,
    );
    label_session(&history, "d028-iterm", TITLE_A, started);
    drop(seeder);
    mac_iterm_fallback_round_trip(&history);
}

#[test]
#[ignore = "manual native GUI fixture; set AGENTURM_D028_GUI_DIR to a new empty directory"]
fn write_manual_native_gui_fixture() {
    let directory = PathBuf::from(
        std::env::var_os("AGENTURM_D028_GUI_DIR")
            .expect("set AGENTURM_D028_GUI_DIR to a new empty directory"),
    );
    if directory.exists() {
        assert!(
            std::fs::read_dir(&directory).unwrap().next().is_none(),
            "AGENTURM_D028_GUI_DIR must be new or empty"
        );
    } else {
        std::fs::create_dir_all(&directory).unwrap();
    }
    let directory = directory.canonicalize().unwrap();
    let home = directory.join("home");
    let workspace = directory.join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let history = NamedHistory {
        root: directory.clone(),
        home,
        workspace,
        database: directory.join("history.sqlite"),
        cleanup: false,
    };
    let started = now_ns();
    let mut seeder = Seeder::new(&history);
    seeder.request(
        "d028-manual",
        "turn-manual-1",
        "manual-pause-1",
        "paused",
        started,
    );
    label_session(&history, "d028-manual", TITLE_A, started);
    let empty = directory.join("empty-path");
    std::fs::create_dir(&empty).unwrap();
    let baseline = isolated_command(
        &history,
        &empty,
        &[
            "attention",
            "watch",
            "--once",
            "--desktop",
            "--db",
            history.database.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(
        baseline.status.success(),
        "{}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    std::thread::sleep(Duration::from_millis(2));
    let fresh = now_ns();
    seeder.request(
        "d028-manual",
        "turn-manual-2",
        "manual-pause-2",
        "paused",
        fresh,
    );
    println!("HOME={}", history.home.display());
    println!("DB={}", history.database.display());
    println!("WORKSPACE={}", history.workspace.display());
    println!("TITLE={TITLE_A}");
    println!("COPY_MARKER={COPY_MARKER}");
    println!(
        "GUI launch: env -i HOME={} PATH=/usr/bin:/bin LANG=C.UTF-8 TERM=xterm-256color TMPDIR={} {} cockpit --db {}",
        history.home.display(),
        directory.display(),
        env!("CARGO_BIN_EXE_agenturm"),
        history.database.display()
    );
    println!(
        "Notification check: {} attention watch --once --desktop --db {}",
        env!("CARGO_BIN_EXE_agenturm"),
        history.database.display()
    );
    println!("Cleanup: rm -rf {}", directory.display());
}

fn find_tmux() -> Option<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    paths.extend(
        ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
            .into_iter()
            .map(PathBuf::from),
    );
    paths
        .into_iter()
        .map(|directory| directory.join("tmux"))
        .find(|candidate| {
            candidate.is_file()
                && std::fs::metadata(candidate)
                    .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
        })
}

fn tmux_command(tmux: &Path, socket: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(tmux)
        .arg("-S")
        .arg(socket)
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("AGENTURM_CLASSIC_HOME", "1")
        .env_remove("TMUX")
        .output()
        .expect("run isolated tmux")
}

fn tmux_text(tmux: &Path, socket: &Path, home: &Path, args: &[&str]) -> String {
    let output = tmux_command(tmux, socket, home, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

struct ShortTmuxSocket {
    directory: PathBuf,
    socket: PathBuf,
}

impl ShortTmuxSocket {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;

        loop {
            let sequence = NEXT_ROOT.fetch_add(1, Ordering::Relaxed);
            let directory = PathBuf::from("/tmp").join(format!(
                "agenturm-d028-s-{}-{}",
                std::process::id(),
                sequence
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {
                    let socket = directory.join("tmux.sock");
                    return Self { directory, socket };
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create short tmux socket directory: {error}"),
            }
        }
    }
}

impl Drop for ShortTmuxSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

struct TmuxServer {
    tmux: PathBuf,
    socket: PathBuf,
    home: PathBuf,
}

impl Drop for TmuxServer {
    fn drop(&mut self) {
        let _ = tmux_command(&self.tmux, &self.socket, &self.home, &["kill-server"]);
    }
}
