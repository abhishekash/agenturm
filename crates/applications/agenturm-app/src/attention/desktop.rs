//! Desktop delivery for recent native requests with comparable source clocks.

use super::{Snapshot, snapshot_report};
use crate::{
    HistoryReader,
    cockpit_workflows::{apply_seen, project_requests, request_key},
};
use agenturm_kernel::native_review::{NativeRequestKind, NativeRequestState};
use agenturm_kernel::workflow_notifications::{
    WorkflowDeliveryState, WorkflowNotificationAuthority,
};
use agenturm_kernel::{
    Observation, ObservationKind, ObservationPage, ObservationQuery, ReadSnapshot,
};
use agenturm_store::{DesktopAttentionRequest, MAX_WORKSPACE_PAGE_SIZE, WorkspaceLedger};
use agenturm_ui::{RequestEntry, RequestProof};
use serde::Serialize;
use std::collections::HashMap;
#[cfg(any(target_os = "macos", test))]
use std::ffi::OsString;
#[cfg(any(target_os = "macos", test))]
use std::io::Read;
#[cfg(any(target_os = "macos", test))]
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const HISTORY_PAGE_SIZE: usize = 5_000;
const FRESHNESS_NS: u64 = 15_000_000_000;

#[cfg(target_os = "linux")]
mod legacy;
#[cfg(target_os = "linux")]
pub(super) use legacy::watch_legacy;
#[cfg(target_os = "linux")]
mod native_http;

pub(super) mod workflow;
#[cfg(target_os = "linux")]
pub(super) use native_http::snapshot_remote;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Delivery {
    DeferredIncomplete,
    DeferredSourceClock,
    DeferredHistoryChanged,
    DeferredPolicyChanged,
    Delivered,
    Unavailable,
    Failed,
    Uncertain,
}

struct Inventory {
    requests: Vec<RequestEntry>,
    partial: bool,
    candidates: Result<Vec<DesktopAttentionRequest>, Delivery>,
}

impl Inventory {
    fn report(self, delivery: Option<Delivery>) -> Snapshot {
        snapshot_report(self.requests, self.partial, delivery)
    }
}

pub(super) fn current_position(
    store: &impl HistoryReader,
) -> Result<(String, ReadSnapshot), String> {
    let identity = store
        .workspace_history_identity()
        .ok_or("Desktop attention requires an established history identity")?;
    let page = store.query_observations(&ObservationQuery::latest(1))?;
    Ok((identity, page.snapshot_id))
}

pub(super) fn snapshot(
    store: &impl HistoryReader,
    ledger: &WorkspaceLedger,
    stop: &AtomicBool,
    current: impl Fn() -> Result<(String, ReadSnapshot), String>,
) -> Result<Snapshot, String> {
    workflow::observe(store, ledger, stop, true, None, |expected| {
        let (history_identity, snapshot_id) = current()?;
        if !(WorkflowNotificationAuthority {
            history_identity,
            snapshot_id,
        })
        .includes(expected)
        {
            return Err("Workflow history changed. Refresh Workflow.".into());
        }
        Ok(())
    })
}

fn project_inventory(
    page: &ObservationPage,
    ledger: &WorkspaceLedger,
    identity: &str,
    now: u64,
) -> Result<Inventory, String> {
    let proof = RequestProof {
        snapshot_id: page.snapshot_id,
        history_identity: Some(identity.to_owned()),
    };
    let mut requests = project_requests(&page.observations, &proof);
    let cutoff = now.saturating_sub(FRESHNESS_NS);
    let fresh_overflow = requests
        .get(MAX_WORKSPACE_PAGE_SIZE)
        .is_some_and(|row| row.timestamp >= cutoff);
    let partial = requests.len() > MAX_WORKSPACE_PAGE_SIZE || page.has_more;
    requests.truncate(MAX_WORKSPACE_PAGE_SIZE);
    apply_seen(ledger, &mut requests)?;
    // The Store selects the newest page and returns its rows chronologically.
    let complete = !fresh_overflow
        && covers_clock_window(
            page.has_more,
            page.observations.first().map(|row| row.observed_at_unix_ns),
            cutoff,
        );
    if !complete {
        return Ok(Inventory {
            requests,
            partial,
            candidates: Err(Delivery::DeferredIncomplete),
        });
    }

    let native_requests = page
        .observations
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::NativeRequest(_) => Some((
                (row.harness_id.as_str(), row.event_id.as_str(), row.revision),
                row,
            )),
            _ => None,
        })
        .collect::<HashMap<_, _>>();
    let mut candidates = Vec::new();
    for row in requests
        .iter()
        .filter(|row| !row.seen && row.timestamp >= cutoff)
    {
        if row.timestamp > now || !has_comparable_clock(row, &native_requests) {
            return Ok(Inventory {
                requests,
                partial,
                candidates: Err(Delivery::DeferredSourceClock),
            });
        }
        let (anchor, event_id, revision) = request_key(row)?;
        candidates.push(DesktopAttentionRequest {
            anchor,
            event_id,
            revision,
            observed_at_unix_ns: row.timestamp,
        });
    }

    Ok(Inventory {
        requests,
        partial,
        candidates: Ok(candidates),
    })
}

fn covers_clock_window(has_older_rows: bool, last_timestamp: Option<u64>, cutoff: u64) -> bool {
    !has_older_rows || last_timestamp.is_some_and(|timestamp| timestamp < cutoff)
}

fn has_comparable_clock(
    row: &RequestEntry,
    native_requests: &HashMap<(&str, &str, u32), &Observation>,
) -> bool {
    let Some(expected) = notification_request_kind(&row.reason) else {
        return false;
    };
    let Some(base) = row
        .event_id
        .strip_suffix(":lifecycle")
        .filter(|base| base.starts_with("codex:"))
    else {
        return false;
    };
    let companion = format!("{base}:native-request");
    native_requests.get(&(row.owner.source.as_str(), companion.as_str(), row.revision))
        .is_some_and(|fact| {
            matches!(&fact.kind, ObservationKind::NativeRequest(request)
                if request.request_kind == expected && request.state == NativeRequestState::Requested)
                && fact.identity.session_id.as_deref() == Some(&row.owner.session)
                && fact.identity.worker_id == row.owner.worker
                && fact.identity.turn_id == row.owner.turn
                && fact.observed_at_unix_ns == row.timestamp
        })
}

struct Notifier {
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    child: Option<std::process::Child>,
    #[cfg(any(target_os = "macos", test))]
    stderr: Option<std::thread::JoinHandle<Vec<u8>>>,
    #[cfg(any(target_os = "macos", test))]
    darwin: bool,
    outcome: Option<(Delivery, WorkflowDeliveryState)>,
}

impl Notifier {
    fn completed(delivery: Delivery, state: WorkflowDeliveryState) -> Self {
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos", test))]
            child: None,
            #[cfg(any(target_os = "macos", test))]
            stderr: None,
            #[cfg(any(target_os = "macos", test))]
            darwin: false,
            outcome: Some((delivery, state)),
        }
    }

    fn wait(self, stop: &AtomicBool) -> (Delivery, WorkflowDeliveryState) {
        self.outcome
            .unwrap_or_else(|| self.wait_child(stop, Duration::from_secs(3)))
    }

    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    fn wait_child(
        mut self,
        stop: &AtomicBool,
        timeout: Duration,
    ) -> (Delivery, WorkflowDeliveryState) {
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        let deadline = Instant::now() + timeout;
        let child = self.child.as_mut().expect("started notifier child");
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.child.take();
                    #[cfg(any(target_os = "macos", test))]
                    if self.darwin {
                        let stderr = self
                            .stderr
                            .take()
                            .and_then(|reader| reader.join().ok())
                            .unwrap_or_default();
                        return classify_darwin_result(
                            status.success(),
                            status.code(),
                            &String::from_utf8_lossy(&stderr),
                        );
                    }
                    #[cfg(any(target_os = "macos", test))]
                    let _ = self.stderr.take().map(|reader| reader.join());
                    return if status.success() {
                        (Delivery::Delivered, WorkflowDeliveryState::Delivered)
                    } else if status.code().is_some() {
                        (Delivery::Failed, WorkflowDeliveryState::Failed)
                    } else {
                        (Delivery::Uncertain, WorkflowDeliveryState::Uncertain)
                    };
                }
                Ok(None) if Instant::now() < deadline && !stop.load(Ordering::Relaxed) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    if let Some(mut child) = self.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    #[cfg(any(target_os = "macos", test))]
                    let _ = self.stderr.take().map(|reader| reader.join());
                    return (Delivery::Uncertain, WorkflowDeliveryState::Uncertain);
                }
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", test)))]
    fn wait_child(
        self,
        _stop: &AtomicBool,
        _timeout: Duration,
    ) -> (Delivery, WorkflowDeliveryState) {
        (Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
impl Drop for Notifier {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// Notification banners can appear on a locked or shared screen. Report the
// verified request kind, never a command, question, path, or session title.
fn notification_body(
    claimed: usize,
    alerts: usize,
    requests: impl Iterator<Item = NativeRequestKind>,
) -> String {
    let (mut approvals, mut inputs) = (0, 0);
    for kind in requests {
        match kind {
            NativeRequestKind::Approval => approvals += 1,
            NativeRequestKind::UserInput => inputs += 1,
        }
    }
    let generic = claimed.saturating_sub(alerts + approvals + inputs);
    let parts = [
        (approvals, "Approval requested", "approval requests"),
        (inputs, "Input requested", "input requests"),
        (generic, "Attention request", "attention requests"),
        (alerts, "Workflow alert", "workflow alerts"),
    ]
    .into_iter()
    .filter_map(|(count, single, many)| match count {
        0 => None,
        1 => Some(single.to_owned()),
        _ => Some(format!("{count} {many}")),
    })
    .collect::<Vec<_>>()
    .join(" · ");
    if alerts > 0 {
        format!("{parts}. Open Workflow to inspect.")
    } else {
        format!("{parts}. Open Agenturm to inspect and respond in the agent terminal.")
    }
}

fn notification_request_kind(reason: &str) -> Option<NativeRequestKind> {
    match reason {
        "codex_approval_request" => Some(NativeRequestKind::Approval),
        "codex_user_input_request" => Some(NativeRequestKind::UserInput),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn start_notifier(body: &str) -> Notifier {
    use std::{
        io::ErrorKind,
        process::{Command, Stdio},
    };

    match Command::new("notify-send")
        .args(["--app-name=Agenturm", "--", "Agenturm attention", body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => Notifier {
            child: Some(child),
            #[cfg(any(target_os = "macos", test))]
            stderr: None,
            #[cfg(any(target_os = "macos", test))]
            darwin: false,
            outcome: None,
        },
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Notifier::completed(Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
        }
        Err(_) => Notifier::completed(Delivery::Failed, WorkflowDeliveryState::Failed),
    }
}

#[cfg(target_os = "macos")]
fn start_notifier(body: &str) -> Notifier {
    start_darwin_notifier_with(Path::new("osascript"), body)
}

#[cfg(any(target_os = "macos", test))]
const DARWIN_NOTIFICATION_TITLE: &str = "Agenturm attention";

// Bodies travel as argv values and are never interpolated into this script.
// A background SSH or headless session is not a GUI notification target.
#[cfg(any(target_os = "macos", test))]
const DARWIN_NOTIFICATION_SCRIPT: &str = r#"on run argv
  if (do shell script "/bin/launchctl managername") is not "Aqua" then error "no graphical session" number -10810
  display notification (item 2 of argv) with title (item 1 of argv)
end run"#;

#[cfg(any(target_os = "macos", test))]
fn darwin_notification_arguments(body: &str) -> Vec<OsString> {
    vec![
        OsString::from("-e"),
        OsString::from(DARWIN_NOTIFICATION_SCRIPT),
        OsString::from(DARWIN_NOTIFICATION_TITLE),
        OsString::from(body),
    ]
}

#[cfg(any(target_os = "macos", test))]
fn read_bounded(mut reader: impl Read, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if kept.len() < limit {
                    let end = (limit - kept.len()).min(count);
                    kept.extend_from_slice(&buffer[..end]);
                }
            }
        }
    }
    kept
}

#[cfg(any(target_os = "macos", test))]
fn classify_darwin_result(
    success: bool,
    code: Option<i32>,
    stderr: &str,
) -> (Delivery, WorkflowDeliveryState) {
    let message = stderr.to_ascii_lowercase();
    let unavailable = [
        "-10810",
        "-1743",
        "-600",
        "not authorized",
        "not permitted",
        "not allowed",
        "denied",
        "authorization",
        "notifications are disabled",
        "notifications are not allowed",
        "notification permission",
        "application isn't running",
        "no graphical session",
        "no user session",
    ]
    .iter()
    .any(|needle| message.contains(needle));
    if unavailable {
        (Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
    } else if success {
        (Delivery::Delivered, WorkflowDeliveryState::Delivered)
    } else if code.is_some() {
        (Delivery::Failed, WorkflowDeliveryState::Failed)
    } else {
        (Delivery::Uncertain, WorkflowDeliveryState::Uncertain)
    }
}

#[cfg(any(target_os = "macos", test))]
fn start_darwin_notifier_with(program: &Path, body: &str) -> Notifier {
    use std::io::ErrorKind;
    use std::process::{Command, Stdio};

    match Command::new(program)
        .args(darwin_notification_arguments(body))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(mut child) => {
            let stderr = child
                .stderr
                .take()
                .map(|pipe| std::thread::spawn(move || read_bounded(pipe, 4096)));
            Notifier {
                child: Some(child),
                stderr,
                darwin: true,
                outcome: None,
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Notifier::completed(Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
        }
        Err(_) => Notifier::completed(Delivery::Failed, WorkflowDeliveryState::Failed),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn start_notifier(_body: &str) -> Notifier {
    Notifier::completed(Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
}

#[cfg(target_os = "linux")]
fn notify(claimed: usize, stop: &AtomicBool) -> Delivery {
    start_notifier(&notification_body(claimed, 0, std::iter::empty()))
        .wait(stop)
        .0
}

#[cfg(test)]
mod tests {
    use super::{NativeRequestKind, covers_clock_window, notification_body};

    #[test]
    fn desktop_banners_name_request_kinds_and_keep_workflow_action() {
        assert_eq!(
            notification_body(
                2,
                0,
                [NativeRequestKind::Approval, NativeRequestKind::UserInput].into_iter()
            ),
            "Approval requested · Input requested. Open Agenturm to inspect and respond in the agent terminal."
        );
        assert_eq!(
            notification_body(4, 1, [NativeRequestKind::UserInput; 2].into_iter()),
            "2 input requests · Attention request · Workflow alert. Open Workflow to inspect."
        );
    }

    #[test]
    fn a_partial_history_covers_the_fresh_window_only_past_its_boundary() {
        assert!(covers_clock_window(false, None, 100));
        assert!(!covers_clock_window(true, None, 100));
        assert!(covers_clock_window(true, Some(99), 100));
        assert!(!covers_clock_window(true, Some(100), 100));
        assert!(!covers_clock_window(true, Some(101), 100));
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod darwin_transport_tests {
    use super::{
        DARWIN_NOTIFICATION_SCRIPT, DARWIN_NOTIFICATION_TITLE, Delivery, NativeRequestKind,
        WorkflowDeliveryState, classify_darwin_result, darwin_notification_arguments,
        notification_body, read_bounded, start_darwin_notifier_with,
    };
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "agenturm-darwin-notification-{}-{}-{nonce}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn script(&self, name: &str, body: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn capture_calls(path: &PathBuf) -> Vec<OsString> {
        fs::read(path)
            .unwrap()
            .split(|byte| *byte == 0)
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| OsString::from(String::from_utf8(bytes.to_vec()).unwrap()))
            .collect()
    }

    #[test]
    fn darwin_transport_uses_fixed_script_and_passes_minimal_body_as_argv() {
        let mut args = darwin_notification_arguments("Approval requested.");
        assert_eq!(args.len(), 4);
        assert_eq!(args.remove(0), "-e");
        assert_eq!(args[0], DARWIN_NOTIFICATION_SCRIPT);
        assert_eq!(args[1], DARWIN_NOTIFICATION_TITLE);
        assert_eq!(args[2], "Approval requested.");
        assert!(!DARWIN_NOTIFICATION_SCRIPT.contains("Approval requested."));
        assert!(!DARWIN_NOTIFICATION_SCRIPT.contains("SECRET_PROMPT_SENTINEL"));
        assert!(DARWIN_NOTIFICATION_SCRIPT.contains("item 2 of argv"));
        assert!(DARWIN_NOTIFICATION_SCRIPT.contains("item 1 of argv"));
        assert!(DARWIN_NOTIFICATION_SCRIPT.contains("/bin/launchctl managername"));
    }

    #[test]
    fn darwin_result_classification_is_honest_about_permission_gui_and_failure() {
        let delivered = (Delivery::Delivered, WorkflowDeliveryState::Delivered);
        let unavailable = (Delivery::Unavailable, WorkflowDeliveryState::Unavailable);
        let failed = (Delivery::Failed, WorkflowDeliveryState::Failed);
        let uncertain = (Delivery::Uncertain, WorkflowDeliveryState::Uncertain);
        assert_eq!(classify_darwin_result(true, Some(0), ""), delivered);
        assert_eq!(
            classify_darwin_result(
                false,
                Some(1),
                "execution error: Not authorized to send notifications. (-1743)"
            ),
            unavailable
        );
        assert_eq!(
            classify_darwin_result(
                false,
                Some(1),
                "execution error: An error of type -10810 has occurred. (-10810)"
            ),
            unavailable
        );
        assert_eq!(
            classify_darwin_result(false, Some(1), "Notifications are not allowed."),
            unavailable
        );
        assert_eq!(
            classify_darwin_result(true, Some(0), "execution error: permission denied"),
            unavailable
        );
        assert_eq!(
            classify_darwin_result(false, Some(1), "execution error: unknown failure"),
            failed
        );
        assert_eq!(classify_darwin_result(false, None, ""), uncertain);
        assert!(WorkflowDeliveryState::Unavailable.retryable());
        assert!(!WorkflowDeliveryState::Uncertain.retryable());
    }

    #[test]
    fn fake_darwin_command_receives_fixed_argv_without_private_body_in_script() {
        let scratch = Scratch::new();
        let capture = scratch.0.join("args");
        let script = scratch.script(
            "osascript",
            &format!(
                "#!/bin/sh\nprintf '%s\\000' \"$@\" > '{}'\nexit 0\n",
                capture.display()
            ),
        );
        let body = notification_body(1, 0, [NativeRequestKind::Approval].into_iter());
        let (delivery, state) =
            start_darwin_notifier_with(&script, &body).wait(&AtomicBool::new(false));
        assert_eq!(
            (delivery, state),
            (Delivery::Delivered, WorkflowDeliveryState::Delivered)
        );
        let captured = capture_calls(&capture);
        assert_eq!(captured.len(), 4);
        assert_eq!(captured[0], "-e");
        assert_eq!(captured[1], DARWIN_NOTIFICATION_SCRIPT);
        assert_eq!(captured[2], DARWIN_NOTIFICATION_TITLE);
        assert_eq!(captured[3], body.as_str());
        assert_eq!(
            body,
            "Approval requested. Open Agenturm to inspect and respond in the agent terminal."
        );
        assert!(
            !captured[1]
                .to_string_lossy()
                .contains("Approval requested.")
        );
    }

    #[test]
    fn missing_and_denied_darwin_notifiers_are_unavailable_without_blocking() {
        let scratch = Scratch::new();
        let missing = scratch.0.join("missing-osascript");
        let stop = AtomicBool::new(false);
        assert_eq!(
            start_darwin_notifier_with(&missing, "Approval requested.").wait(&stop),
            (Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
        );
        let denied = scratch.script(
            "denied-osascript",
            "#!/bin/sh\nprintf 'execution error: Notifications are not allowed. (-1743)\\n' >&2\nexit 1\n",
        );
        assert_eq!(
            start_darwin_notifier_with(&denied, "Approval requested.").wait(&stop),
            (Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
        );
        let no_gui = scratch.script(
            "headless-osascript",
            "#!/bin/sh\nprintf 'execution error: An error of type -10810 has occurred.\\n' >&2\nexit 1\n",
        );
        assert_eq!(
            start_darwin_notifier_with(&no_gui, "Approval requested.").wait(&stop),
            (Delivery::Unavailable, WorkflowDeliveryState::Unavailable)
        );
        let failed = scratch.script(
            "failing-osascript",
            "#!/bin/sh\nprintf 'execution error: something else\\n' >&2\nexit 1\n",
        );
        assert_eq!(
            start_darwin_notifier_with(&failed, "Approval requested.").wait(&stop),
            (Delivery::Failed, WorkflowDeliveryState::Failed)
        );
    }

    #[test]
    fn darwin_notifier_timeout_and_cancellation_are_uncertain_and_kill_the_child() {
        let scratch = Scratch::new();
        let slow = scratch.script("slow-osascript", "#!/bin/sh\nexec sleep 5\n");
        let stop = AtomicBool::new(false);
        assert_eq!(
            start_darwin_notifier_with(&slow, "Approval requested.")
                .wait_child(&stop, Duration::from_millis(100)),
            (Delivery::Uncertain, WorkflowDeliveryState::Uncertain)
        );
        let stopped = AtomicBool::new(true);
        assert_eq!(
            start_darwin_notifier_with(&slow, "Approval requested.")
                .wait_child(&stopped, Duration::from_secs(3)),
            (Delivery::Uncertain, WorkflowDeliveryState::Uncertain)
        );
    }

    #[test]
    fn stderr_capture_is_bounded() {
        let bytes = read_bounded(std::io::Cursor::new(vec![b'x'; 10_000]), 64);
        assert_eq!(bytes.len(), 64);
        assert!(bytes.iter().all(|byte| *byte == b'x'));
    }
}
