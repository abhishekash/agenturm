//! Cockpit launcher for an existing tmux session or a new graphical terminal window.

use super::parse_os_command;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const FLAG: &str = "--new-window";
const HANDOFF: &str = "__cockpit-window";
const MAX_HANDOFF_BYTES: usize = 32 * 1024;
const ENVIRONMENT: [&str; 4] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "AGENTURM_CONTENT_CONFIG",
];
const INVALID_HANDOFF: &str = "Invalid cockpit window handoff";
const NO_TERMINAL: &str = "No supported terminal launcher is available. Use an existing tmux session, run cockpit in your current terminal, or use cockpit --once.";
const STALE_WORKSPACE: &str = "The requested workspace is no longer available. Run cockpit in your current terminal, or use cockpit --once.";
#[cfg(any(test, target_os = "macos"))]
const MAC_TERMINAL_UNAVAILABLE: &str = "Cannot open a new macOS terminal window (the terminal is missing, no graphical session is available, or automation failed). Use an existing tmux session, run cockpit in your current terminal, or use cockpit --once.";
#[cfg(any(test, target_os = "macos"))]
const MAC_AUTOMATION_DENIED: &str = "macOS denied Terminal automation. Allow Agenturm to control Terminal in System Settings → Privacy & Security → Automation, use an existing tmux session, run cockpit in your current terminal, or use cockpit --once.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowOptions(Mode);

#[derive(Clone, Debug, Eq, PartialEq)]
enum Mode {
    Launch(Vec<OsString>),
    Resume(Handoff),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    directory: Vec<u8>,
    arguments: Vec<Vec<u8>>,
    environment: [Option<Vec<u8>>; ENVIRONMENT.len()],
}

fn cockpit_invocation<T: AsRef<OsStr>>(args: &[T]) -> bool {
    let arg = |index: usize| args.get(index).map(AsRef::as_ref);
    let is = |index, value: &str| arg(index).is_some_and(|argument| argument == value);
    is(0, "cockpit")
        || (cfg!(target_os = "linux")
            && is(0, "broker")
            && (is(1, "cockpit") || (is(1, "--broker-config") && is(3, "cockpit"))))
}

pub(super) fn handles<T: AsRef<OsStr>>(args: &[T]) -> bool {
    args.first().is_some_and(|arg| arg.as_ref() == HANDOFF)
        || (cockpit_invocation(args) && args.iter().any(|arg| arg.as_ref() == FLAG))
}

pub(super) fn parse(args: &[OsString]) -> Result<WindowOptions, String> {
    let Some(first) = args.first() else {
        return Err(INVALID_HANDOFF.into());
    };
    if first == HANDOFF {
        let [_, encoded] = args else {
            return Err(INVALID_HANDOFF.into());
        };
        return Handoff::decode(encoded).map(|handoff| WindowOptions(Mode::Resume(handoff)));
    }
    let duplicates = args.iter().filter(|argument| *argument == FLAG).count();
    if duplicates != 1 {
        return Err("Specify --new-window once".into());
    }
    if args.iter().any(|argument| argument == "--once") {
        return Err(
            "--new-window requires an interactive cockpit. For a snapshot, use cockpit --once."
                .into(),
        );
    }
    let children: Vec<_> = args
        .iter()
        .filter(|argument| *argument != FLAG)
        .cloned()
        .collect();
    parse_os_command(&children)?;
    Ok(WindowOptions(Mode::Launch(children)))
}

impl Handoff {
    fn from_invocation(args: &[OsString]) -> Result<Self, String> {
        let directory = std::env::current_dir()
            .map_err(|error| format!("Cannot get the cockpit working directory: {error}"))?;
        Ok(Self {
            directory: directory.into_os_string().into_vec(),
            arguments: args
                .iter()
                .map(|argument| argument.as_bytes().to_vec())
                .collect(),
            environment: ENVIRONMENT.map(|name| std::env::var_os(name).map(OsStringExt::into_vec)),
        })
    }

    fn encode(&self) -> Result<String, String> {
        let bytes = serde_json::to_vec(self).map_err(|_| INVALID_HANDOFF)?;
        if bytes.len() > MAX_HANDOFF_BYTES {
            return Err("Cockpit window arguments exceed the launch limit".into());
        }
        let mut encoded = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            write!(encoded, "{byte:02x}").expect("write to string");
        }
        Ok(encoded)
    }

    fn decode(encoded: &OsStr) -> Result<Self, String> {
        let encoded = encoded.as_bytes();
        let (pairs, trailing) = encoded.as_chunks::<2>();
        if encoded.is_empty() || !trailing.is_empty() || pairs.len() > MAX_HANDOFF_BYTES {
            return Err(INVALID_HANDOFF.into());
        }
        let bytes = pairs
            .iter()
            .map(|[high, low]| {
                let high = (*high as char).to_digit(16)? as u8;
                let low = (*low as char).to_digit(16)? as u8;
                Some((high << 4) | low)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or(INVALID_HANDOFF)?;
        let handoff: Self = serde_json::from_slice(&bytes).map_err(|_| INVALID_HANDOFF)?;
        if !cockpit_invocation(
            &handoff
                .arguments
                .iter()
                .map(|arg| OsStr::from_bytes(arg))
                .collect::<Vec<_>>(),
        ) || handoff
            .arguments
            .iter()
            .any(|arg| [FLAG.as_bytes(), b"--once"].contains(&arg.as_slice()))
            || !Path::new(OsStr::from_bytes(&handoff.directory)).is_absolute()
            || std::iter::once(&handoff.directory)
                .chain(&handoff.arguments)
                .chain(handoff.environment.iter().flatten())
                .any(|bytes| bytes.contains(&0))
        {
            return Err(INVALID_HANDOFF.into());
        }
        Ok(handoff)
    }

    fn resume(&self, executable: &Path) -> Result<ExitCode, String> {
        let directory = PathBuf::from(OsStr::from_bytes(&self.directory));
        if !directory.is_dir() {
            return Err(STALE_WORKSPACE.into());
        }
        let mut child = Command::new(executable);
        child.current_dir(directory);
        child.args(self.arguments.iter().map(|arg| OsStr::from_bytes(arg)));
        for (name, value) in ENVIRONMENT.into_iter().zip(&self.environment) {
            if let Some(value) = value {
                child.env(name, OsStr::from_bytes(value));
            } else {
                child.env_remove(name);
            }
        }
        Err(format!(
            "Cannot start cockpit in the new window: {}",
            child.exec()
        ))
    }
}

fn tmux_target() -> Option<String> {
    let environment = std::env::var_os("TMUX")?;
    let session = environment.as_bytes().rsplit(|byte| *byte == b',').next()?;
    if environment.as_bytes().contains(&b',')
        && !session.is_empty()
        && session.len() <= 10
        && session.iter().all(u8::is_ascii_digit)
    {
        Some(format!("${}:", std::str::from_utf8(session).ok()?))
    } else {
        None
    }
}

pub fn execute(options: &WindowOptions) -> Result<ExitCode, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Cannot locate the running Agenturm binary: {error}"))?;
    let arguments = match &options.0 {
        Mode::Launch(arguments) => arguments,
        Mode::Resume(handoff) => return handoff.resume(&executable),
    };
    let encoded = Handoff::from_invocation(arguments)?.encode()?;
    if let Some(target) = tmux_target() {
        // tmux parses semicolon separators at its command boundary even
        // when given distinct argv elements. The carry data is hexadecimal.
        if executable.as_os_str().as_bytes().contains(&b';') {
            return Err(
                "The Agenturm executable path cannot contain a semicolon when launching from tmux"
                    .into(),
            );
        }
        if let Some(code) = launch(
            "tmux",
            &["new-window", "-t", &target, "-n", "Agenturm", "--"],
            &executable,
            &encoded,
        )? {
            return Ok(code);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(code) = launch_macos(&executable, &encoded)? {
        return Ok(code);
    }
    #[cfg(target_os = "linux")]
    if ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        for (terminal, flags) in [
            ("gnome-terminal", &["--wait", "--"][..]),
            ("konsole", &["--nofork", "-e"][..]),
            ("xterm", &["-e"][..]),
        ] {
            if let Some(code) = launch(terminal, flags, &executable, &encoded)? {
                return Ok(code);
            }
        }
    }
    Err(NO_TERMINAL.into())
}

#[cfg(any(test, target_os = "macos"))]
const TERMINAL_SCRIPT: &str = r#"on run argv
  set binaryPath to item 1 of argv
  set windowFlag to item 2 of argv
  set handoffCode to item 3 of argv
  set commandText to (quoted form of binaryPath) & " " & (quoted form of windowFlag) & " " & (quoted form of handoffCode)
  tell application "Terminal"
    activate
    do script commandText
  end tell
end run"#;

#[cfg(any(test, target_os = "macos"))]
const ITERM_SCRIPT: &str = r#"on run argv
  set binaryPath to item 1 of argv
  set windowFlag to item 2 of argv
  set handoffCode to item 3 of argv
  set commandText to (quoted form of binaryPath) & " " & (quoted form of windowFlag) & " " & (quoted form of handoffCode)
  tell application id "com.googlecode.iterm2"
    activate
    create window with default profile command commandText
  end tell
end run"#;

#[cfg(target_os = "macos")]
fn launch_macos(executable: &Path, encoded: &str) -> Result<Option<ExitCode>, String> {
    let term_program = std::env::var_os("TERM_PROGRAM");
    launch_macos_with(
        Path::new("osascript"),
        executable,
        encoded,
        term_program.as_deref(),
    )
}

#[cfg(any(test, target_os = "macos"))]
fn launch_macos_with(
    osascript: &Path,
    executable: &Path,
    encoded: &str,
    term_program: Option<&OsStr>,
) -> Result<Option<ExitCode>, String> {
    let mut candidates = Vec::new();
    if term_program.is_some_and(|value| value == OsStr::new("iTerm.app")) {
        candidates.push(("iTerm2", ITERM_SCRIPT));
    }
    candidates.push(("Terminal", TERMINAL_SCRIPT));
    let mut failed = false;
    for (name, script) in candidates {
        let output = match Command::new(osascript)
            .arg("-e")
            .arg(script)
            .arg(executable)
            .args([HANDOFF, encoded])
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(format!(
                    "Cannot launch macOS {name} automation: {error}. Use an existing tmux session, run cockpit in your current terminal, or use cockpit --once."
                ));
            }
        };
        if output.status.success() {
            return Ok(Some(crate::trace_run::exit_code(output.status)));
        }
        let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
        if [
            "-1743",
            "not authorized",
            "not permitted",
            "not allowed",
            "apple events",
            "automation",
        ]
        .iter()
        .any(|needle| stderr.contains(*needle))
        {
            return Err(MAC_AUTOMATION_DENIED.into());
        }
        failed = true;
    }
    if failed {
        return Err(MAC_TERMINAL_UNAVAILABLE.into());
    }
    Ok(None)
}

fn launch(
    terminal: &str,
    flags: &[&str],
    executable: &Path,
    encoded: &str,
) -> Result<Option<ExitCode>, String> {
    let status = match Command::new(terminal)
        .args(flags)
        .arg(executable)
        .args([HANDOFF, encoded])
        .status()
    {
        Ok(status) => status,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot launch {terminal}: {error}")),
    };
    if !status.success() {
        eprintln!("{terminal} returned {status}");
    }
    Ok(Some(crate::trace_run::exit_code(status)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn encoded_json(value: &serde_json::Value) -> String {
        serde_json::to_vec(value)
            .unwrap()
            .into_iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn valid_handoff() -> Handoff {
        Handoff {
            directory: b"/tmp/agenturm window".to_vec(),
            arguments: vec![
                b"cockpit".to_vec(),
                b"--db".to_vec(),
                b"history.sqlite".to_vec(),
            ],
            environment: [
                Some(b"/tmp/home".to_vec()),
                None,
                Some(b"/tmp/state".to_vec()),
                None,
            ],
        }
    }

    #[test]
    fn parse_requires_one_explicit_new_window_request() {
        assert!(!handles(&os_args(&["cockpit"])));
        assert!(!handles(&os_args(&["--new-window"])));
        assert!(handles(&os_args(&["cockpit", "--new-window"])));
        assert!(matches!(
            parse_os_command(&os_args(&["--new-window"])),
            Ok(crate::Command::Window(_))
        ));
        let options = parse(&os_args(&[
            "cockpit",
            "--db",
            "history.sqlite",
            "--new-window",
        ]))
        .expect("valid launch request");
        assert_eq!(
            options.0,
            Mode::Launch(os_args(&["cockpit", "--db", "history.sqlite"]))
        );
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
            let error = parse(&os_args(&arguments)).expect_err("invalid request");
            assert!(error.contains(message), "{error}");
        }
        assert!(parse(&[]).is_err());
    }

    #[test]
    fn handoff_roundtrips_non_ascii_context_and_environment() {
        let handoff = Handoff {
            directory: "/tmp/project ; résumé – 日本語".as_bytes().to_vec(),
            arguments: vec![
                b"cockpit".to_vec(),
                b"--db".to_vec(),
                "history ; echo 'quote' \"double\" $(touch unexpected) – 日本語.sqlite"
                    .as_bytes()
                    .to_vec(),
            ],
            environment: [
                Some("/tmp/home – ünïcode".as_bytes().to_vec()),
                None,
                Some(b"/tmp/state".to_vec()),
                Some(b"/tmp/content config.json".to_vec()),
            ],
        };
        let encoded = handoff.encode().expect("encode handoff");
        assert!(encoded.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let decoded = Handoff::decode(OsStr::new(&encoded)).expect("decode handoff");
        assert_eq!(decoded, handoff);
    }

    #[test]
    fn handoff_rejects_malformed_oversized_and_recursive_payloads() {
        let valid = valid_handoff();
        let encoded = valid.encode().expect("encode valid handoff");
        assert_eq!(Handoff::decode(OsStr::new(&encoded)).unwrap(), valid);
        for malformed in ["", "0", "zz", "00"] {
            assert!(
                Handoff::decode(OsStr::new(malformed)).is_err(),
                "{malformed}"
            );
        }

        let directory = b"/tmp/agenturm-window";
        let arguments = |args: &[&str]| {
            json!(
                args.iter()
                    .map(|arg| arg.as_bytes().to_vec())
                    .collect::<Vec<_>>()
            )
        };
        let environment = json!([null, null, null, null]);
        for payload in [
            json!({
                "directory": directory,
                "arguments": arguments(&["cockpit"]),
                "environment": environment,
                "unexpected": true,
            }),
            json!({
                "directory": b"relative/path",
                "arguments": arguments(&["cockpit"]),
                "environment": environment,
            }),
            json!({
                "directory": b"/tmp/with\0nul",
                "arguments": arguments(&["cockpit"]),
                "environment": environment,
            }),
            json!({
                "directory": directory,
                "arguments": arguments(&["run", "unexpected"]),
                "environment": environment,
            }),
            json!({
                "directory": directory,
                "arguments": arguments(&["cockpit", "--new-window"]),
                "environment": environment,
            }),
            json!({
                "directory": directory,
                "arguments": arguments(&["cockpit", "--once"]),
                "environment": environment,
            }),
            json!({
                "directory": directory,
                "arguments": arguments(&["__cockpit-window", "00"]),
                "environment": environment,
            }),
            json!({
                "directory": directory,
                "arguments": arguments(&["cockpit"]),
                "environment": json!([null, null, null]),
            }),
        ] {
            let encoded = encoded_json(&payload);
            assert!(Handoff::decode(OsStr::new(&encoded)).is_err(), "{payload}");
        }

        let oversized_encoded = "61".repeat(MAX_HANDOFF_BYTES + 1);
        assert!(Handoff::decode(OsStr::new(&oversized_encoded)).is_err());
        let oversized = Handoff {
            arguments: vec![
                b"cockpit".to_vec(),
                b"--db".to_vec(),
                vec![b'a'; MAX_HANDOFF_BYTES],
            ],
            ..valid
        };
        assert!(
            oversized
                .encode()
                .expect_err("oversized handoff rejected")
                .contains("launch limit")
        );
    }

    #[test]
    fn resume_reports_a_stale_workspace_without_starting_the_cockpit() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-stale-workspace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(!directory.exists());
        let handoff = Handoff {
            directory: directory.into_os_string().into_vec(),
            arguments: vec![b"cockpit".to_vec()],
            environment: std::array::from_fn(|_| None),
        };
        let error = handoff
            .resume(Path::new("/bin/true"))
            .expect_err("stale workspace must not execute");
        assert!(error.contains("no longer available"), "{error}");
        assert!(error.contains("current terminal"), "{error}");
    }

    struct TempLauncher {
        root: PathBuf,
        path: PathBuf,
    }

    impl TempLauncher {
        fn new(body: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            use std::sync::atomic::{AtomicUsize, Ordering};

            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "agenturm-mac-launcher-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("osascript");
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { root, path }
        }

        fn captured(&self) -> Vec<Vec<u8>> {
            std::fs::read(self.path.with_extension("capture"))
                .unwrap()
                .split(|byte| *byte == 0)
                .filter(|bytes| !bytes.is_empty())
                .map(<[u8]>::to_vec)
                .collect()
        }
    }

    impl Drop for TempLauncher {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn mac_launcher_passes_opaque_argv_and_prefers_iterm_when_asked() {
        let launcher =
            TempLauncher::new("#!/bin/sh\nprintf '%s\\000' \"$@\" > \"$0.capture\"\nexit 0\n");
        let executable = Path::new("/tmp/bin dir 'agenturm' – 日本語");
        let result = launch_macos_with(&launcher.path, executable, "00ff", None);
        let code = result.expect("launch succeeds").expect("launcher exists");
        assert_eq!(code, ExitCode::SUCCESS);
        let captured = launcher.captured();
        assert_eq!(captured.len(), 5);
        assert_eq!(captured[0], b"-e");
        let script = String::from_utf8(captured[1].clone()).unwrap();
        assert!(script.contains("tell application \"Terminal\""), "{script}");
        assert!(script.contains("item 1 of argv"), "{script}");
        assert!(script.contains("quoted form of"), "{script}");
        assert!(!script.contains(FLAG), "{script}");
        assert_eq!(captured[2], executable.as_os_str().as_bytes());
        assert_eq!(captured[3], HANDOFF.as_bytes());
        assert_eq!(captured[4], b"00ff");
        assert!(
            !script.contains(std::str::from_utf8(executable.as_os_str().as_bytes()).unwrap()),
            "{script}"
        );

        let iterm =
            TempLauncher::new("#!/bin/sh\nprintf '%s\\000' \"$@\" > \"$0.capture\"\nexit 0\n");
        let code = launch_macos_with(
            &iterm.path,
            executable,
            "00ff",
            Some(OsStr::new("iTerm.app")),
        )
        .expect("iTerm launch succeeds")
        .expect("launcher exists");
        assert_eq!(code, ExitCode::SUCCESS);
        let captured = iterm.captured();
        let script = String::from_utf8(captured[1].clone()).unwrap();
        assert!(script.contains("com.googlecode.iterm2"), "{script}");
        assert!(!script.contains(FLAG), "{script}");
    }

    #[test]
    fn mac_launcher_falls_back_from_iterm_and_reports_recoverable_failures() {
        let fallback = TempLauncher::new(
            r#"#!/bin/sh
printf '%s\000' "$2" >> "$0.log"
case "$2" in
  *com.googlecode.iterm2*) exit 1 ;;
esac
exit 0
"#,
        );
        let result = launch_macos_with(
            &fallback.path,
            Path::new("/bin/true"),
            "00",
            Some(OsStr::new("iTerm.app")),
        );
        assert_eq!(result.unwrap(), Some(ExitCode::SUCCESS));
        let log = std::fs::read(fallback.path.with_extension("log")).unwrap();
        let calls: Vec<_> = log
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .map(|entry| String::from_utf8(entry.to_vec()).unwrap())
            .collect();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].contains("com.googlecode.iterm2"), "{calls:?}");
        assert!(
            calls[1].contains("tell application \"Terminal\""),
            "{calls:?}"
        );

        let denied = TempLauncher::new(
            "#!/bin/sh\nprintf 'execution error: Not authorized to send Apple events to Terminal. (-1743)\\n' >&2\nexit 1\n",
        );
        let error = launch_macos_with(&denied.path, Path::new("/bin/true"), "00", None)
            .expect_err("denied automation is recoverable");
        assert_eq!(error, MAC_AUTOMATION_DENIED);
        assert!(error.contains("System Settings"), "{error}");
        assert!(error.contains("current terminal"), "{error}");

        let missing_gui = TempLauncher::new(
            r#"#!/bin/sh
printf "execution error: Application isn't running. (-600)\n" >&2
exit 1
"#,
        );
        let error = launch_macos_with(&missing_gui.path, Path::new("/bin/true"), "00", None)
            .expect_err("missing GUI is recoverable");
        assert_eq!(error, MAC_TERMINAL_UNAVAILABLE);
        assert!(error.contains("current terminal"), "{error}");

        let missing = temp_missing_launcher();
        assert_eq!(
            launch_macos_with(&missing, Path::new("/bin/true"), "00", None).unwrap(),
            None
        );
    }

    fn temp_missing_launcher() -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agenturm-missing-launcher-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        root.join("osascript")
    }
}
