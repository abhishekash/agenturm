#![cfg(any(target_os = "linux", target_os = "macos"))]

use serde_json::{Value, json};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const CAPTURE: &str = r#"#!/bin/sh
printf '%s\000' "$@" > "$AGENTURM_TEST_WINDOW_CAPTURE"
exit 23
"#;

#[cfg(target_os = "macos")]
const CAPTURE: &str = r#"#!/bin/sh
printf '%s\000' "$@" > "$AGENTURM_TEST_WINDOW_CAPTURE"
exit 0
"#;

#[cfg(target_os = "linux")]
const CAPTURE_STATUS: Option<i32> = Some(23);
#[cfg(target_os = "macos")]
const CAPTURE_STATUS: Option<i32> = Some(0);

#[cfg(target_os = "linux")]
fn capture_launcher(test: &Fixture) {
    test.launcher("gnome-terminal", CAPTURE);
}

#[cfg(target_os = "macos")]
fn capture_launcher(test: &Fixture) {
    test.launcher("osascript", CAPTURE);
}

#[cfg(target_os = "linux")]
fn capture_environment() -> &'static [(&'static str, &'static str)] {
    &[("DISPLAY", ":1")]
}

#[cfg(target_os = "macos")]
fn capture_environment() -> &'static [(&'static str, &'static str)] {
    &[]
}

#[cfg(target_os = "linux")]
#[test]
fn graphical_launcher_receives_opaque_arguments_and_returns_its_status() {
    let test = Fixture::new();
    test.launcher("gnome-terminal", CAPTURE);
    let path = "history ; echo confidential; $(touch unexpected).sqlite";
    let result = test.run(
        &["cockpit", "--db", path, "--new-window"],
        &[("DISPLAY", ":1")],
    );
    assert_eq!(result.status.code(), Some(23));
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains(path));
    let captured = test.captured();
    assert_eq!(&captured[..2], ["--wait", "--"]);
    assert_eq!(
        PathBuf::from(&captured[2]),
        std::fs::canonicalize(env!("CARGO_BIN_EXE_agenturm")).unwrap()
    );
    assert_eq!(captured[3], "__cockpit-window");
    assert!(!captured.iter().any(|argument| argument.contains(path)));
    let handoff = decode(&captured[4]);
    assert_eq!(
        handoff["arguments"],
        json!([b"cockpit".as_slice(), b"--db".as_slice(), path.as_bytes()])
    );
    assert_eq!(
        handoff["directory"],
        json!(test.working.as_os_str().as_bytes())
    );
    assert!(!test.working.join(path).exists());
    assert!(!test.working.join("unexpected").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn tmux_targets_caller_session_and_broker_syntax_does_not_open_history() {
    let test = Fixture::new();
    test.launcher("tmux", CAPTURE);
    let config = "missing broker ;.json";
    let result = test.run(
        &[
            "broker",
            "--broker-config",
            config,
            "cockpit",
            "--new-window",
        ],
        &[("TMUX", "/tmp/tmux-test,123,4")],
    );
    assert_eq!(result.status.code(), Some(23));
    let capture = test.captured();
    assert_eq!(
        &capture[..6],
        ["new-window", "-t", "$4:", "-n", "Agenturm", "--"]
    );
    assert_eq!(capture[7], "__cockpit-window");
    assert_eq!(
        decode(&capture[8])["arguments"],
        json!([
            b"broker".as_slice(),
            b"--broker-config".as_slice(),
            config.as_bytes(),
            b"cockpit".as_slice()
        ])
    );
    assert!(!test.working.join(config).exists());
    assert!(!test.working.join("broker-history").exists());
}

#[test]
fn opaque_handoff_preserves_unicode_quotes_metacharacters_and_allowlisted_environment() {
    let test = Fixture::new();
    capture_launcher(&test);
    let path = "history ; echo 'confidential' \"$(touch unexpected)\" `id` résumé – 日本語.sqlite";
    let config = "/tmp/config ; résumé – 日本語";
    let content = "/tmp/content – ünïcode.json";
    let mut environment = capture_environment().to_vec();
    environment.extend([
        ("XDG_CONFIG_HOME", config),
        ("AGENTURM_CONTENT_CONFIG", content),
        ("AGENTURM_TEST_WINDOW_SECRET", "SECRET_SENTINEL_9f2c"),
        ("OPENAI_API_KEY", "sk-secret-sentinel"),
    ]);
    let result = test.run(&["cockpit", "--db", path, "--new-window"], &environment);
    assert_eq!(result.status.code(), CAPTURE_STATUS);
    assert!(result.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&result.stderr).contains(path));
    let captured = test.captured();
    assert_eq!(
        PathBuf::from(&captured[2]),
        std::fs::canonicalize(env!("CARGO_BIN_EXE_agenturm")).unwrap()
    );
    assert_eq!(captured[3], "__cockpit-window");
    assert!(!captured.iter().any(|argument| argument.contains(path)));
    let raw = decode_raw(&captured[4]);
    let raw_text = String::from_utf8_lossy(&raw);
    assert!(!raw_text.contains("SECRET_SENTINEL"));
    assert!(!raw_text.contains("sk-secret-sentinel"));
    let handoff = decode(&captured[4]);
    assert_eq!(
        handoff["arguments"],
        json!([b"cockpit".as_slice(), b"--db".as_slice(), path.as_bytes()])
    );
    assert_eq!(
        handoff["directory"],
        json!(test.working.as_os_str().as_bytes())
    );
    assert_eq!(
        handoff["environment"],
        json!([
            test.root.as_os_str().as_bytes(),
            config.as_bytes(),
            test.root.join("state").as_os_str().as_bytes(),
            content.as_bytes()
        ])
    );
    let serialized = serde_json::to_string(&handoff).unwrap();
    assert!(!serialized.contains("SECRET_SENTINEL"));
    assert!(!serialized.contains("sk-secret-sentinel"));
    assert!(!test.working.join("unexpected").exists());
}

#[test]
fn resumed_handoff_restores_unicode_working_directory_and_arguments() {
    let test = Fixture::new();
    let relative = "history ; résumé – 日本語.sqlite";
    std::fs::write(test.working.join(relative), "invalid local history fixture").unwrap();
    let expected = test.run(&["cockpit", "--db", relative], &[]);
    assert_eq!(expected.status.code(), Some(1));
    let expected = String::from_utf8(expected.stderr).unwrap();
    assert!(expected.contains("file is not a database"), "{expected}");
    let payload = encode_handoff(
        test.working.as_os_str().as_bytes(),
        &[b"cockpit", b"--db", relative.as_bytes()],
        [
            Some(test.root.as_os_str().as_bytes()),
            None,
            Some(test.root.join("state").as_os_str().as_bytes()),
            None,
        ],
    );
    let error = test.run(&["__cockpit-window", &payload], &[]);
    assert_eq!(error.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&error.stderr);
    assert!(stderr.starts_with(&expected), "{stderr}");
}

#[test]
fn stale_workspace_handoff_is_recoverable() {
    let test = Fixture::new();
    let payload = encode_handoff(
        test.working.as_os_str().as_bytes(),
        &[b"cockpit", b"--db", b"history.sqlite"],
        [None; 4],
    );
    std::fs::remove_dir_all(&test.working).unwrap();
    let result = test.run_in(&test.root, &["__cockpit-window", &payload], &[]);
    assert_eq!(result.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("no longer available"), "{stderr}");
    assert!(stderr.contains("current terminal"), "{stderr}");
}

#[test]
fn rejects_invalid_modes_malformed_handoffs_and_missing_launcher_before_startup() {
    let test = Fixture::new();
    capture_launcher(&test);
    for (arguments, message) in [
        (
            vec!["cockpit", "--new-window", "--once"],
            "interactive cockpit",
        ),
        (
            vec!["cockpit", "--new-window", "--new-window"],
            "Specify --new-window once",
        ),
        (
            vec!["__cockpit-window", "0"],
            "Invalid cockpit window handoff",
        ),
    ] {
        let result = test.run(&arguments, &[]);
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains(message));
    }
    let payload = json!({
        "directory": test.working.as_os_str().as_bytes(),
        "arguments": [b"run".as_slice(), b"unexpected".as_slice()],
        "environment": [null, null, null, null],
    })
    .to_string()
    .bytes()
    .map(|byte| format!("{byte:02x}"))
    .collect::<String>();
    let result = test.run(&["__cockpit-window", &payload], &[]);
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid cockpit window handoff"));

    for arguments in [
        vec![b"cockpit".as_slice(), b"--new-window".as_slice()],
        vec![b"cockpit".as_slice(), b"--once".as_slice()],
        vec![b"__cockpit-window".as_slice(), b"00".as_slice()],
    ] {
        let payload = encode_handoff(
            test.working.as_os_str().as_bytes(),
            &arguments,
            [None, None, None, None],
        );
        let result = test.run(&["__cockpit-window", &payload], &[]);
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid cockpit window handoff"));
    }
    let relative = encode_handoff(
        b"relative/workspace",
        &[b"cockpit"],
        [None, None, None, None],
    );
    let result = test.run(&["__cockpit-window", &relative], &[]);
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid cockpit window handoff"));

    let oversized = "61".repeat(33 * 1024);
    let result = test.run(&["__cockpit-window", &oversized], &[]);
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid cockpit window handoff"));

    assert!(
        !test.root.join("capture").exists(),
        "invalid requests must not invoke the terminal launcher"
    );

    let missing = Fixture::new();
    let result = missing.run(&["cockpit", "--new-window", "--db", "missing.sqlite"], &[]);
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("No supported terminal launcher"));
    assert!(!missing.working.join("missing.sqlite").exists());
}

#[test]
fn rejects_oversized_launch_before_invoking_a_launcher() {
    let test = Fixture::new();
    capture_launcher(&test);
    let oversized = "a".repeat(33 * 1024);
    let result = test.run(
        &["cockpit", "--new-window", "--db", &oversized],
        capture_environment(),
    );
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("exceed the launch limit"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!test.root.join("capture").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn mac_osascript_launches_terminal_with_structured_argv() {
    let test = Fixture::new();
    test.launcher("osascript", CAPTURE);
    let result = test.run(
        &["cockpit", "--new-window", "--db", "history résumé.sqlite"],
        &[],
    );
    assert_eq!(result.status.code(), Some(0));
    let captured = test.captured();
    assert_eq!(captured[0], "-e");
    let script = &captured[1];
    assert!(script.contains("tell application \"Terminal\""), "{script}");
    assert!(script.contains("item 1 of argv"), "{script}");
    assert!(script.contains("quoted form of"), "{script}");
    assert!(!script.contains("history résumé.sqlite"), "{script}");
    assert_eq!(
        PathBuf::from(&captured[2]),
        std::fs::canonicalize(env!("CARGO_BIN_EXE_agenturm")).unwrap()
    );
    assert_eq!(captured[3], "__cockpit-window");
    assert!(!captured.iter().any(|argument| argument.contains("history")));
    let handoff = decode(&captured[4]);
    assert_eq!(
        handoff["arguments"],
        json!([
            b"cockpit".as_slice(),
            b"--db".as_slice(),
            "history résumé.sqlite".as_bytes()
        ])
    );
    assert_eq!(
        handoff["directory"],
        json!(test.working.as_os_str().as_bytes())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn mac_iterm_is_selected_when_running_inside_iterm() {
    let test = Fixture::new();
    test.launcher("osascript", CAPTURE);
    let result = test.run(
        &["cockpit", "--new-window"],
        &[("TERM_PROGRAM", "iTerm.app")],
    );
    assert_eq!(result.status.code(), Some(0));
    let captured = test.captured();
    assert!(
        captured[1].contains("com.googlecode.iterm2"),
        "{}",
        captured[1]
    );
    assert_eq!(captured[3], "__cockpit-window");
}

#[cfg(target_os = "macos")]
#[test]
fn mac_automation_denial_missing_gui_and_missing_terminal_are_recoverable() {
    for (script, expected) in [
        (
            r#"#!/bin/sh
printf 'execution error: Not authorized to send Apple events to Terminal. (-1743)\n' >&2
exit 1
"#,
            "denied Terminal automation",
        ),
        (
            r#"#!/bin/sh
printf 'execution error: Application isn\x27t running. (-600)\n' >&2
exit 1
"#,
            "Cannot open a new macOS terminal window",
        ),
        (
            r#"#!/bin/sh
printf 'Unable to find application named Terminal\n' >&2
exit 1
"#,
            "Cannot open a new macOS terminal window",
        ),
    ] {
        let test = Fixture::new();
        test.launcher("osascript", script);
        let result = test.run(&["cockpit", "--new-window"], &[]);
        assert_eq!(result.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(expected), "{stderr}");
        assert!(stderr.contains("tmux"), "{stderr}");
        assert!(stderr.contains("current terminal"), "{stderr}");
        assert!(stderr.contains("--once"), "{stderr}");
    }
}

#[test]
fn tmux_new_window_restores_exact_context_in_an_isolated_pane() {
    let Some(tmux_path) = find_in_path("tmux") else {
        return;
    };
    let test = Fixture::new();
    std::os::unix::fs::symlink(&tmux_path, test.root.join("tmux")).unwrap();
    let socket = test.root.join("tmux.sock");
    let start = tmux_command(
        &tmux_path,
        &socket,
        &test.root,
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
        "{}",
        String::from_utf8_lossy(&start.stderr)
    );
    let _server = TmuxServer {
        tmux: tmux_path.clone(),
        socket: socket.clone(),
        home: test.root.clone(),
    };
    let options = tmux_command(
        &tmux_path,
        &socket,
        &test.root,
        &["set-option", "-g", "remain-on-exit", "on"],
    );
    assert!(
        options.status.success(),
        "{}",
        String::from_utf8_lossy(&options.stderr)
    );
    let pid = tmux_text(
        &tmux_path,
        &socket,
        &test.root,
        &["display-message", "-p", "-t", "agenturm", "#{pid}"],
    );
    let session = tmux_text(
        &tmux_path,
        &socket,
        &test.root,
        &["display-message", "-p", "-t", "agenturm", "#{session_id}"],
    );
    let session = session.trim().trim_start_matches('$');
    assert!(session.chars().all(|character| character.is_ascii_digit()));
    let tmux_env = format!("{},{},{}", socket.display(), pid.trim(), session);

    let relative = "history ; résumé – 日本語.sqlite";
    std::fs::write(test.working.join(relative), "invalid local history fixture").unwrap();
    let expected = test.run(&["cockpit", "--db", relative], &[]);
    assert_eq!(expected.status.code(), Some(1));
    let expected = String::from_utf8(expected.stderr).unwrap();
    assert!(expected.contains("file is not a database"), "{expected}");
    let result = test.run(
        &["cockpit", "--new-window", "--db", relative],
        &[("TMUX", &tmux_env)],
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let captured = loop {
        let listing = tmux_command(
            &tmux_path,
            &socket,
            &test.root,
            &[
                "list-windows",
                "-t",
                "agenturm",
                "-F",
                "#{window_name}|#{pane_dead}",
            ],
        );
        let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
        if listing.lines().any(|line| line == "Agenturm|1") {
            let pane = tmux_command(
                &tmux_path,
                &socket,
                &test.root,
                &["capture-pane", "-p", "-S", "-", "-t", "agenturm:Agenturm"],
            );
            let captured = String::from_utf8_lossy(&pane.stdout).into_owned();
            if captured.contains("cockpit failed") {
                break captured;
            }
        }
        assert!(
            Instant::now() < deadline,
            "tmux pane did not settle: {listing}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(captured.contains("file is not a database"), "{captured}");
    assert!(captured.contains("cockpit failed"), "{captured}");
    let count = tmux_text(
        &tmux_path,
        &socket,
        &test.root,
        &["list-windows", "-t", "agenturm", "-F", "#{window_name}"],
    );
    assert_eq!(
        count.lines().filter(|line| *line == "Agenturm").count(),
        1,
        "{count}"
    );
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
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

fn decode_raw(encoded: &str) -> Vec<u8> {
    (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).unwrap())
        .collect()
}

fn decode(encoded: &str) -> Value {
    serde_json::from_slice(&decode_raw(encoded)).unwrap()
}

fn encode_handoff(
    directory: &[u8],
    arguments: &[&[u8]],
    environment: [Option<&[u8]>; 4],
) -> String {
    let value = json!({
        "directory": directory,
        "arguments": arguments
            .iter()
            .map(|argument| argument.to_vec())
            .collect::<Vec<_>>(),
        "environment": environment.map(|value| value.map(<[u8]>::to_vec)),
    });
    serde_json::to_vec(&value)
        .unwrap()
        .into_iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct Fixture {
    root: PathBuf,
    working: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-window-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let working = root.join("project ; résumé – 日本語");
        std::fs::create_dir(&working).unwrap();
        let working = std::fs::canonicalize(&working).unwrap();
        Self { root, working }
    }

    fn launcher(&self, name: &str, script: &str) {
        let launcher = self.root.join(name);
        std::fs::write(&launcher, script).unwrap();
        std::fs::set_permissions(launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.run_in(&self.working, args, env)
    }

    fn run_in(&self, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agenturm"))
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("HOME", &self.root)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("PATH", &self.root)
            .env("AGENTURM_TEST_WINDOW_CAPTURE", self.root.join("capture"))
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    fn captured(&self) -> Vec<String> {
        std::fs::read(self.root.join("capture"))
            .unwrap()
            .split(|byte| *byte == 0)
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| OsStr::from_bytes(bytes).to_str().unwrap().to_owned())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
