//! Explicit exports of already loaded, public view metadata.
#[path = "workspace/workspace_summary.rs"]
pub(crate) mod workspace_summary;
use super::{MetricRow, visible_text};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

pub const MAX_VIEW_EXPORT_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_CLIPBOARD_BYTES: usize = 16 * 1024;
#[cfg(unix)]
const NATIVE_CLIPBOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Clone, Debug)]
pub struct LoadedView {
    pub title: String,
    pub scope: String,
    pub rows: Vec<MetricRow>,
    pub truncated: bool,
}

impl LoadedView {
    /// A single selected evidence row, explicitly separate from its loaded
    /// page. The UI shell decides which of these two documents a copy/export
    /// action targets.
    pub fn selected_evidence(
        title: impl Into<String>,
        scope: impl Into<String>,
        row: &crate::EvidenceRow,
        references: &[MetricRow],
        position: usize,
        total: usize,
    ) -> Self {
        let mut rows = row.details.clone();
        rows.extend_from_slice(references);
        Self {
            title: title.into(),
            scope: format!(
                "{} · selected row {} of {} · loaded page only",
                scope.into(),
                position.saturating_add(1),
                total
            ),
            rows,
            truncated: false,
        }
    }

    /// This describes the displayed metadata, never an admission receipt.
    pub fn plain_text(&self) -> Result<String, String> {
        let mut text = format!(
            "{}\n{}\nLoaded metadata view; not an evidence receipt.\nCoverage: {} · rows: {}\n\n",
            visible_text(&self.title),
            visible_text(&self.scope),
            if self.truncated {
                "the loaded page is partial"
            } else {
                "the loaded page only"
            },
            self.rows.len()
        );
        if text.len() > MAX_VIEW_EXPORT_BYTES {
            return Err("Loaded view exceeds the export limit".into());
        }
        for row in &self.rows {
            // Bound before allocating sanitized copies as control escapes can grow.
            if row.label.len().saturating_add(row.value.len()) > MAX_VIEW_EXPORT_BYTES {
                return Err("Loaded view exceeds the export limit".into());
            }
            text.push_str(&visible_text(&row.label));
            text.push_str(": ");
            text.push_str(&visible_text(&row.value));
            text.push('\n');
            if text.len() > MAX_VIEW_EXPORT_BYTES {
                return Err("Loaded view exceeds the export limit".into());
            }
        }
        Ok(text)
    }
}

/// A bounded OSC 52 write request. Terminal support/permission is not assumed.
pub(crate) fn clipboard_request(text: &str) -> Result<Vec<u8>, String> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err("View is too large for clipboard; use x to export it".into());
    }
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = b"\x1b]52;c;".to_vec();
    for bytes in text.as_bytes().chunks(3) {
        let a = bytes[0];
        let b = bytes.get(1).copied().unwrap_or(0);
        let c = bytes.get(2).copied().unwrap_or(0);
        output.push(ALPHABET[usize::from(a >> 2)]);
        output.push(ALPHABET[usize::from(((a & 3) << 4) | (b >> 4))]);
        output.push(if bytes.len() > 1 {
            ALPHABET[usize::from(((b & 15) << 2) | (c >> 6))]
        } else {
            b'='
        });
        output.push(if bytes.len() > 2 {
            ALPHABET[usize::from(c & 63)]
        } else {
            b'='
        });
    }
    output.push(7);
    Ok(output)
}

/// Terminal and remote policy for an explicit copy. A remote terminal owns the
/// user's local clipboard, so it must receive OSC 52 through that terminal even
/// when the host itself is macOS. Local macOS uses its native pasteboard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClipboardPolicy {
    pub(crate) macos: bool,
    pub(crate) remote_terminal: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardBackend {
    NativeMacos,
    TerminalOsc52,
}

impl ClipboardPolicy {
    pub(crate) fn current() -> Self {
        Self::resolve(cfg!(target_os = "macos"), |name| std::env::var_os(name))
    }

    pub(crate) fn resolve(
        macos: bool,
        environment: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Self {
        const REMOTE_VARIABLES: [&str; 5] = [
            "SSH_CONNECTION",
            "SSH_CLIENT",
            "SSH_TTY",
            "MOSH_CONNECTION",
            "MOSH_TTY",
        ];
        let remote_terminal = REMOTE_VARIABLES
            .iter()
            .any(|name| environment(name).is_some_and(|value| !value.is_empty()));
        Self {
            macos,
            remote_terminal,
        }
    }

    pub(crate) fn backend(self) -> ClipboardBackend {
        if self.macos && !self.remote_terminal {
            ClipboardBackend::NativeMacos
        } else {
            ClipboardBackend::TerminalOsc52
        }
    }
}

/// A validated, bounded copy plan. The payload is captured only after the
/// caller has established current content authority, and the backend is chosen
/// only after selection validation, byte cap and cancellation checks pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardDelivery {
    Native { payload: Vec<u8> },
    Terminal { request: Vec<u8> },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeClipboardError {
    Unavailable,
    Cancelled,
    Timeout,
    Denied,
    ClosedPipe,
    Oversize,
    Empty,
    Failed,
}

impl NativeClipboardError {
    pub(crate) fn public_message(self) -> &'static str {
        match self {
            Self::Unavailable => "Native clipboard is unavailable",
            Self::Cancelled => "Clipboard copy cancelled",
            Self::Timeout => "Native clipboard did not respond in time",
            Self::Denied => "Native clipboard denied the write",
            Self::ClosedPipe => "Native clipboard closed before reading the selection",
            Self::Oversize => "Selected content is too large for the native clipboard",
            Self::Empty => "Nothing selected to copy",
            Self::Failed => "Native clipboard failed",
        }
    }
}

/// Validate an explicit selection and choose exactly one copy backend.
pub(crate) fn prepare_clipboard_copy(
    selection: Option<&str>,
    cancelled: &AtomicBool,
    policy: ClipboardPolicy,
) -> Result<ClipboardDelivery, String> {
    let text = selection.ok_or_else(|| "Selected content is no longer available".to_owned())?;
    if cancelled.load(Ordering::Acquire) {
        return Err("Clipboard copy cancelled".into());
    }
    if text.is_empty() {
        return Err("Nothing selected to copy".into());
    }
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err("View is too large for clipboard; use x to export it".into());
    }
    match policy.backend() {
        ClipboardBackend::NativeMacos => Ok(ClipboardDelivery::Native {
            payload: text.as_bytes().to_vec(),
        }),
        ClipboardBackend::TerminalOsc52 => Ok(ClipboardDelivery::Terminal {
            request: clipboard_request(text)?,
        }),
    }
}

/// Map a native backend result consistently for both asynchronous UI delivery
/// and injected-sink tests. A native attempt is never followed by a terminal
/// copy unless it failed before writing (`Unavailable`), which prevents
/// double-delivering an authorized selection.
fn complete_native_copy(
    payload: &[u8],
    result: Result<(), NativeClipboardError>,
    cancelled: &AtomicBool,
) -> NativeClipboardOutcome {
    match result {
        Ok(()) => NativeClipboardOutcome::Copied,
        Err(NativeClipboardError::Cancelled) => NativeClipboardOutcome::Cancelled,
        Err(NativeClipboardError::Unavailable) => {
            if cancelled.load(Ordering::Acquire) {
                return NativeClipboardOutcome::Cancelled;
            }
            match std::str::from_utf8(payload)
                .ok()
                .and_then(|text| clipboard_request(text).ok())
            {
                Some(request) => NativeClipboardOutcome::TerminalFallback(request),
                None => NativeClipboardOutcome::Failed(
                    "Clipboard copy could not be prepared for the terminal".into(),
                ),
            }
        }
        Err(error) => NativeClipboardOutcome::Failed(error.public_message().into()),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NativeClipboardOutcome {
    Copied,
    TerminalFallback(Vec<u8>),
    Failed(String),
    Cancelled,
}

pub(crate) struct NativeClipboardJob {
    receiver: mpsc::Receiver<NativeClipboardOutcome>,
}

impl NativeClipboardJob {
    pub(crate) fn try_finish(&mut self) -> Option<NativeClipboardOutcome> {
        match self.receiver.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(NativeClipboardOutcome::Failed(
                "Native clipboard worker stopped".into(),
            )),
        }
    }
}

#[cfg(test)]
pub(crate) fn test_native_clipboard_job(outcome: NativeClipboardOutcome) -> NativeClipboardJob {
    let (sender, receiver) = mpsc::channel();
    sender.send(outcome).expect("fake native clipboard job");
    NativeClipboardJob { receiver }
}

/// Start the bounded native pasteboard write without blocking the cockpit.
/// The selection was validated and capped before this worker is created.
pub(crate) fn spawn_native_clipboard_copy(
    payload: Vec<u8>,
    cancelled: Arc<AtomicBool>,
) -> NativeClipboardJob {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let outcome = if cancelled.load(Ordering::Acquire) {
            NativeClipboardOutcome::Cancelled
        } else {
            let result = write_native_clipboard(&payload, &cancelled);
            complete_native_copy(&payload, result, &cancelled)
        };
        let _ = sender.send(outcome);
    });
    NativeClipboardJob { receiver }
}

fn write_native_clipboard(
    payload: &[u8],
    cancelled: &AtomicBool,
) -> Result<(), NativeClipboardError> {
    if payload.len() > MAX_CLIPBOARD_BYTES {
        return Err(NativeClipboardError::Oversize);
    }
    if payload.is_empty() {
        return Err(NativeClipboardError::Empty);
    }
    if cancelled.load(Ordering::Acquire) {
        return Err(NativeClipboardError::Cancelled);
    }
    #[cfg(unix)]
    {
        run_pasteboard_command(
            pbcopy_command(),
            payload,
            cancelled,
            NATIVE_CLIPBOARD_TIMEOUT,
        )
    }
    #[cfg(not(unix))]
    {
        let _ = (payload, cancelled);
        Err(NativeClipboardError::Unavailable)
    }
}

#[cfg(unix)]
fn pbcopy_command() -> std::process::Command {
    // Absolute path, no shell and no content in argv. The payload is written
    // exclusively to stdin by run_pasteboard_command.
    std::process::Command::new("/usr/bin/pbcopy")
}

#[cfg(unix)]
fn run_pasteboard_command(
    mut command: std::process::Command,
    payload: &[u8],
    cancelled: &AtomicBool,
    timeout: std::time::Duration,
) -> Result<(), NativeClipboardError> {
    use std::io::Write;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if cancelled.load(Ordering::Acquire) {
        return Err(NativeClipboardError::Cancelled);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
            NativeClipboardError::Unavailable
        }
        _ => NativeClipboardError::Failed,
    })?;
    let Some(mut stdin) = child.stdin.take() else {
        terminate_child(&mut child);
        return Err(NativeClipboardError::Failed);
    };
    let deadline = Instant::now() + timeout;
    let (write_sender, write_receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let result = stdin.write_all(payload).and_then(|()| stdin.flush());
            let _ = write_sender.send(result);
        });
        let mut write_result: Option<std::io::Result<()>> = None;
        let mut exit_status: Option<std::process::ExitStatus> = None;
        loop {
            if cancelled.load(Ordering::Acquire) {
                terminate_child(&mut child);
                return Err(NativeClipboardError::Cancelled);
            }
            if write_result.is_none() {
                match write_receiver.try_recv() {
                    Ok(result) => write_result = Some(result),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        write_result = Some(Err(std::io::Error::other("clipboard writer stopped")));
                    }
                }
            }
            if let Some(Err(error)) = &write_result {
                terminate_child(&mut child);
                return Err(if error.kind() == std::io::ErrorKind::BrokenPipe {
                    NativeClipboardError::ClosedPipe
                } else {
                    NativeClipboardError::Failed
                });
            }
            if exit_status.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => exit_status = Some(status),
                    Ok(None) => {}
                    Err(_) => {
                        terminate_child(&mut child);
                        return Err(NativeClipboardError::Failed);
                    }
                }
            }
            if write_result.is_some() && exit_status.is_some() {
                return if exit_status.is_some_and(|status| status.success()) {
                    Ok(())
                } else {
                    Err(NativeClipboardError::Denied)
                };
            }
            if Instant::now() >= deadline {
                terminate_child(&mut child);
                return Err(NativeClipboardError::Timeout);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

#[cfg(unix)]
fn terminate_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
pub(crate) trait ClipboardSink {
    fn native(
        &mut self,
        payload: &[u8],
        cancelled: &AtomicBool,
    ) -> Result<(), NativeClipboardError>;
    fn terminal(&mut self, request: &[u8]) -> Result<(), String>;
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardOutcome {
    NativeCopied,
    TerminalRequested,
    TerminalFallback,
}

#[cfg(test)]
pub(crate) fn dispatch_clipboard(
    delivery: ClipboardDelivery,
    cancelled: &AtomicBool,
    sink: &mut dyn ClipboardSink,
) -> Result<ClipboardOutcome, String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("Clipboard copy cancelled".into());
    }
    match delivery {
        ClipboardDelivery::Terminal { request } => {
            sink.terminal(&request)
                .map_err(|error| format!("Clipboard copy failed · {error}"))?;
            Ok(ClipboardOutcome::TerminalRequested)
        }
        ClipboardDelivery::Native { payload } => {
            let result = sink.native(&payload, cancelled);
            match complete_native_copy(&payload, result, cancelled) {
                NativeClipboardOutcome::Copied => Ok(ClipboardOutcome::NativeCopied),
                NativeClipboardOutcome::TerminalFallback(request) => {
                    if cancelled.load(Ordering::Acquire) {
                        return Err("Clipboard copy cancelled".into());
                    }
                    sink.terminal(&request)
                        .map_err(|error| format!("Clipboard copy failed · {error}"))?;
                    Ok(ClipboardOutcome::TerminalFallback)
                }
                NativeClipboardOutcome::Failed(reason) => {
                    Err(format!("Clipboard copy failed · {reason}"))
                }
                NativeClipboardOutcome::Cancelled => Err("Clipboard copy cancelled".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[derive(Default)]
    struct FakeClipboardSink {
        native_result: Option<Result<(), NativeClipboardError>>,
        terminal_result: Option<Result<(), String>>,
        native_payloads: Vec<Vec<u8>>,
        terminal_requests: Vec<Vec<u8>>,
    }

    impl ClipboardSink for FakeClipboardSink {
        fn native(
            &mut self,
            payload: &[u8],
            cancelled: &AtomicBool,
        ) -> Result<(), NativeClipboardError> {
            self.native_payloads.push(payload.to_vec());
            if cancelled.load(Ordering::Acquire) {
                return Err(NativeClipboardError::Cancelled);
            }
            self.native_result.unwrap_or(Ok(()))
        }

        fn terminal(&mut self, request: &[u8]) -> Result<(), String> {
            self.terminal_requests.push(request.to_vec());
            self.terminal_result.clone().unwrap_or(Ok(()))
        }
    }

    fn local_macos() -> ClipboardPolicy {
        ClipboardPolicy {
            macos: true,
            remote_terminal: false,
        }
    }

    fn terminal_macos() -> ClipboardPolicy {
        ClipboardPolicy {
            macos: true,
            remote_terminal: true,
        }
    }

    #[test]
    fn clipboard_encodes_bytes_and_refuses_truncation() {
        assert_eq!(clipboard_request("f").unwrap(), b"\x1b]52;c;Zg==\x07");
        assert_eq!(clipboard_request("fo").unwrap(), b"\x1b]52;c;Zm8=\x07");
        assert_eq!(clipboard_request("foo").unwrap(), b"\x1b]52;c;Zm9v\x07");
        assert_eq!(clipboard_request("猫").unwrap(), b"\x1b]52;c;54yr\x07");
        assert!(clipboard_request(&"a".repeat(MAX_CLIPBOARD_BYTES + 1)).is_err());
    }

    #[test]
    fn clipboard_policy_respects_local_macos_and_remote_terminals() {
        assert_eq!(
            ClipboardPolicy::resolve(true, |_| None).backend(),
            ClipboardBackend::NativeMacos
        );
        assert_eq!(
            ClipboardPolicy::resolve(false, |_| None).backend(),
            ClipboardBackend::TerminalOsc52
        );
        for name in [
            "SSH_CONNECTION",
            "SSH_CLIENT",
            "SSH_TTY",
            "MOSH_CONNECTION",
            "MOSH_TTY",
        ] {
            let policy = ClipboardPolicy::resolve(true, |key| {
                (key == name).then(|| OsString::from("remote"))
            });
            assert_eq!(policy.backend(), ClipboardBackend::TerminalOsc52, "{name}");
        }
        let empty_remote =
            ClipboardPolicy::resolve(true, |key| (key == "SSH_TTY").then(|| OsString::from("")));
        assert_eq!(empty_remote.backend(), ClipboardBackend::NativeMacos);
    }

    #[test]
    fn clipboard_copy_preserves_exact_bytes_for_all_text_shapes() {
        let text = "  spaces \"double\" 'single' 猫\nsecond\r\nthird\t\u{1b}[31mred\u{7}\u{0}";
        let cancelled = AtomicBool::new(false);

        let native = prepare_clipboard_copy(Some(text), &cancelled, local_macos()).unwrap();
        assert_eq!(
            native,
            ClipboardDelivery::Native {
                payload: text.as_bytes().to_vec()
            }
        );
        let mut sink = FakeClipboardSink::default();
        assert_eq!(
            dispatch_clipboard(native, &cancelled, &mut sink),
            Ok(ClipboardOutcome::NativeCopied)
        );
        assert_eq!(sink.native_payloads, vec![text.as_bytes().to_vec()]);
        assert!(sink.terminal_requests.is_empty());

        let terminal = prepare_clipboard_copy(Some(text), &cancelled, terminal_macos()).unwrap();
        assert_eq!(
            terminal,
            ClipboardDelivery::Terminal {
                request: clipboard_request(text).unwrap()
            }
        );
        let mut sink = FakeClipboardSink::default();
        assert_eq!(
            dispatch_clipboard(terminal, &cancelled, &mut sink),
            Ok(ClipboardOutcome::TerminalRequested)
        );
        assert_eq!(
            sink.terminal_requests,
            vec![clipboard_request(text).unwrap()]
        );
        assert!(sink.native_payloads.is_empty());
    }

    #[test]
    fn clipboard_copy_refuses_empty_overflow_revoked_and_cancelled_before_backend() {
        let cancelled = AtomicBool::new(false);
        for policy in [local_macos(), terminal_macos()] {
            assert_eq!(
                prepare_clipboard_copy(None, &cancelled, policy),
                Err("Selected content is no longer available".into())
            );
            assert_eq!(
                prepare_clipboard_copy(Some(""), &cancelled, policy),
                Err("Nothing selected to copy".into())
            );
            assert_eq!(
                prepare_clipboard_copy(
                    Some(&"a".repeat(MAX_CLIPBOARD_BYTES + 1)),
                    &cancelled,
                    policy
                ),
                Err("View is too large for clipboard; use x to export it".into())
            );
        }
        assert_eq!(
            prepare_clipboard_copy(Some("allowed"), &cancelled, local_macos())
                .unwrap()
                .clone(),
            ClipboardDelivery::Native {
                payload: b"allowed".to_vec()
            }
        );
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            prepare_clipboard_copy(Some("allowed"), &cancelled, local_macos()),
            Err("Clipboard copy cancelled".into())
        );
        let mut sink = FakeClipboardSink::default();
        for delivery in [
            ClipboardDelivery::Native {
                payload: b"allowed".to_vec(),
            },
            ClipboardDelivery::Terminal {
                request: clipboard_request("allowed").unwrap(),
            },
        ] {
            assert_eq!(
                dispatch_clipboard(delivery, &cancelled, &mut sink),
                Err("Clipboard copy cancelled".into())
            );
        }
        assert!(sink.native_payloads.is_empty());
        assert!(sink.terminal_requests.is_empty());
    }

    #[test]
    fn clipboard_native_absence_falls_back_to_terminal_once() {
        let cancelled = AtomicBool::new(false);
        let text = "fallback \"marker\" 猫\nline";
        let delivery = prepare_clipboard_copy(Some(text), &cancelled, local_macos()).unwrap();
        let mut sink = FakeClipboardSink {
            native_result: Some(Err(NativeClipboardError::Unavailable)),
            ..Default::default()
        };
        assert_eq!(
            dispatch_clipboard(delivery, &cancelled, &mut sink),
            Ok(ClipboardOutcome::TerminalFallback)
        );
        assert_eq!(sink.native_payloads, vec![text.as_bytes().to_vec()]);
        assert_eq!(
            sink.terminal_requests,
            vec![clipboard_request(text).unwrap()]
        );
    }

    #[test]
    fn clipboard_native_failures_are_visible_without_terminal_fallback() {
        let cancelled = AtomicBool::new(false);
        for error in [
            NativeClipboardError::Timeout,
            NativeClipboardError::Denied,
            NativeClipboardError::ClosedPipe,
            NativeClipboardError::Oversize,
            NativeClipboardError::Empty,
            NativeClipboardError::Failed,
        ] {
            let delivery =
                prepare_clipboard_copy(Some("marker"), &cancelled, local_macos()).unwrap();
            let mut sink = FakeClipboardSink {
                native_result: Some(Err(error)),
                ..Default::default()
            };
            let result = dispatch_clipboard(delivery, &cancelled, &mut sink);
            assert!(
                result
                    .as_ref()
                    .is_err_and(|message| message.starts_with("Clipboard copy failed · ")),
                "{error:?}: {result:?}"
            );
            assert_eq!(sink.native_payloads.len(), 1, "{error:?}");
            assert!(
                sink.terminal_requests.is_empty(),
                "no double delivery for {error:?}"
            );
        }
    }

    #[test]
    fn clipboard_terminal_failure_is_visible_without_success() {
        let cancelled = AtomicBool::new(false);
        let delivery =
            prepare_clipboard_copy(Some("marker"), &cancelled, terminal_macos()).unwrap();
        let mut sink = FakeClipboardSink {
            terminal_result: Some(Err("terminal write failed".into())),
            ..Default::default()
        };
        assert_eq!(
            dispatch_clipboard(delivery, &cancelled, &mut sink),
            Err("Clipboard copy failed · terminal write failed".into())
        );
        assert_eq!(sink.terminal_requests.len(), 1);
        assert!(sink.native_payloads.is_empty());
    }

    #[cfg(unix)]
    fn test_command(program: &str, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(program);
        command.args(args);
        command
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_native_pbcopy_uses_absolute_path_stdin_only_and_no_arguments() {
        let command = pbcopy_command();
        assert_eq!(command.get_program(), "/usr/bin/pbcopy");
        assert_eq!(command.get_args().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_native_backend_absence_is_reported_as_unavailable() {
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_pasteboard_command(
                test_command("/nonexistent-agenturm-pbcopy", &[]),
                b"marker",
                &cancelled,
                std::time::Duration::from_millis(100),
            ),
            Err(NativeClipboardError::Unavailable)
        );
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_native_timeout_and_cancellation_stop_the_child_without_success() {
        let cancelled = AtomicBool::new(false);
        let started = std::time::Instant::now();
        assert_eq!(
            run_pasteboard_command(
                test_command("/bin/sleep", &["5"]),
                b"marker",
                &cancelled,
                std::time::Duration::from_millis(50),
            ),
            Err(NativeClipboardError::Timeout)
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        let cancelled = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(30));
                cancelled.store(true, Ordering::Release);
            });
            let started = std::time::Instant::now();
            assert_eq!(
                run_pasteboard_command(
                    test_command("/bin/sleep", &["5"]),
                    b"marker",
                    &cancelled,
                    std::time::Duration::from_secs(5),
                ),
                Err(NativeClipboardError::Cancelled)
            );
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        });
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_native_denied_and_closed_pipe_failures_are_distinct() {
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_pasteboard_command(
                test_command("/usr/bin/false", &[]),
                b"",
                &cancelled,
                std::time::Duration::from_millis(500),
            ),
            Err(NativeClipboardError::Denied)
        );
        let large = vec![b'x'; 1024 * 1024];
        assert_eq!(
            run_pasteboard_command(
                test_command("/usr/bin/true", &[]),
                &large,
                &cancelled,
                std::time::Duration::from_secs(1),
            ),
            Err(NativeClipboardError::ClosedPipe)
        );
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_native_success_requires_clean_exit_and_stdin_delivery() {
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            run_pasteboard_command(
                test_command("/bin/cat", &[]),
                b"marker",
                &cancelled,
                std::time::Duration::from_secs(1),
            ),
            Ok(())
        );
    }

    #[test]
    fn selected_evidence_export_discloses_its_row_and_page_scope() {
        let row = crate::EvidenceRow {
            cells: vec!["tool".into()],
            details: vec![
                MetricRow {
                    label: "Source".into(),
                    value: "harness.fixture".into(),
                },
                MetricRow {
                    label: "Result".into(),
                    value: "failed\x1b[2J".into(),
                },
            ],
        };
        let view = LoadedView::selected_evidence(
            "Activity · selected evidence",
            "harness.fixture / session",
            &row,
            &[],
            1,
            4,
        );
        assert_eq!(view.rows.len(), 2);
        assert!(view.scope.contains("selected row 2 of 4"));
        assert!(view.scope.contains("loaded page only"));
        let text = view.plain_text().unwrap();
        assert!(text.contains("rows: 2"));
        assert!(text.contains("Source: harness.fixture"));
        assert!(text.contains("Result: failed"));
        assert!(!text.contains('\x1b'));
        assert!(text.contains("not an evidence receipt"));
    }

    #[test]
    fn selected_evidence_export_includes_visible_references_only() {
        let row = crate::EvidenceRow {
            cells: vec!["ok".into()],
            details: vec![MetricRow {
                label: "Owner".into(),
                value: "Codex session".into(),
            }],
        };
        let references = vec![MetricRow {
            label: "Trace".into(),
            value: "exact-trace-id".into(),
        }];
        let view = LoadedView::selected_evidence(
            "Traces · selected evidence",
            "Workspace",
            &row,
            &references,
            0,
            1,
        );
        let text = view.plain_text().unwrap();
        assert!(text.contains("Owner: Codex session"));
        assert!(text.contains("Trace: exact-trace-id"));
        assert!(text.contains("rows: 2"));
    }

    #[test]
    fn display_exports_sanitize_controls_and_identify_their_coverage() {
        let mut view = LoadedView {
            title: "Activity".into(),
            scope: "source/session".into(),
            rows: vec![MetricRow {
                label: "Tool".into(),
                value: "safe\x1b[2J\nnext".into(),
            }],
            truncated: true,
        };
        let text = view.plain_text().unwrap();
        assert!(!text.contains('\x1b'));
        assert!(text.contains("partial"));
        assert!(text.contains("not an evidence receipt"));
        view.rows[0].value = "x".repeat(MAX_VIEW_EXPORT_BYTES);
        assert!(view.plain_text().is_err());
    }
}
