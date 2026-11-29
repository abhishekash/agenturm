use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
};
use agenturm_store::{Store, WorkspaceAnchor, WorkspaceLedger};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[test]
fn attention_cli_reopens_seen_state_and_watches_only_changes() {
    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let workspace = scratch.0.join("history.sqlite.workspace.sqlite");
    let source_id = ExtensionId::parse("harness.codex").unwrap();
    let mut writer = Store::open(&database).unwrap();
    let pending = lifecycle(
        &source_id,
        "request",
        "paused",
        Some("codex_approval_request"),
        1,
    );
    ObservationStore::commit(&mut writer, source_id.as_str(), None, "first", &[pending]).unwrap();

    let status = snapshot(&database, &["status"]);
    assert_eq!(status["type"], "snapshot");
    assert_eq!(status["schema_version"], 1);
    assert_eq!(status["partial"], false);
    assert_eq!(
        status["pending"][0]["reason_code"],
        "codex_approval_request"
    );
    assert_eq!(status["pending"][0]["turn_id"], "turn");
    assert_eq!(status["pending"][0]["seen"], false);
    assert_eq!(snapshot(&database, &["watch", "--once"]), status);
    assert!(!workspace.exists());

    let mut watcher = attention(
        &database,
        &["watch", "--interval-ms", "100", "--max-polls", "20"],
    )
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut output = BufReader::new(watcher.stdout.take().unwrap());
    assert_eq!(next_json(&mut output), status);

    // Allow more than one unchanged poll before the first real update.
    std::thread::sleep(Duration::from_millis(220));
    let anchor = WorkspaceAnchor {
        harness_id: source_id.clone(),
        session_id: "session".into(),
        worker_id: None,
        turn_id: Some("turn".into()),
    };
    let ledger = WorkspaceLedger::open(&database).unwrap();
    ledger.mark_request_seen(&anchor, "request", 0).unwrap();
    let seen = next_json(&mut output);
    assert_eq!(seen["type"], "change");
    assert_eq!(seen["pending"][0]["seen"], true);
    assert_eq!(seen["pending"][0]["event_id"], "request");
    let reopened = snapshot(&database, &["status"]);
    assert_eq!(reopened["pending"], seen["pending"]);

    let completed = lifecycle(&source_id, "completed", "completed", None, 2);
    ObservationStore::commit(
        &mut writer,
        source_id.as_str(),
        Some("first"),
        "second",
        &[completed],
    )
    .unwrap();
    let changed = next_json(&mut output);
    assert_eq!(changed["type"], "change");
    assert!(changed["pending"].as_array().unwrap().is_empty());
    let mut tail = String::new();
    assert_eq!(output.read_line(&mut tail).unwrap(), 0);
    assert!(watcher.wait().unwrap().success());
    assert_eq!(
        snapshot(&database, &["status"])["pending"],
        changed["pending"]
    );
}

#[test]
fn codex_approval_and_kiro_input_resolve_by_runtime_and_replay_cleanly() {
    let scratch = Scratch::new();
    let database = scratch.0.join("demo-history.sqlite");
    let fixtures = [
        ("harness.codex", "codex-session", "codex_approval_request"),
        ("harness.kiro", "kiro-session", "kiro_interaction_pending"),
    ];
    let mut writer = Store::open(&database).unwrap();
    for (source_name, session, reason) in fixtures {
        let source = ExtensionId::parse(source_name).unwrap();
        let mut requested = lifecycle(&source, "request", "paused", Some(reason), 10);
        requested.identity.session_id = Some(session.into());
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            None,
            "requested",
            &[requested],
        )
        .unwrap();
    }
    let quiet_source = ExtensionId::parse("harness.codex").unwrap();
    let mut quiet = lifecycle(&quiet_source, "quiet-active", "running", None, 11);
    quiet.identity.session_id = Some("quiet-session".into());
    ObservationStore::commit(
        &mut writer,
        quiet_source.as_str(),
        Some("requested"),
        "quiet-active",
        &[quiet],
    )
    .unwrap();

    let initial = snapshot(&database, &["status"]);
    assert_eq!(initial["pending"].as_array().unwrap().len(), 2);
    let codex = initial["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source_id"] == "harness.codex")
        .unwrap();
    assert_eq!(codex["reason_code"], "codex_approval_request");
    assert_eq!(codex["session_id"], "codex-session");
    let kiro = initial["pending"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["source_id"] == "harness.kiro")
        .unwrap();
    assert_eq!(kiro["reason_code"], "kiro_interaction_pending");
    assert_eq!(kiro["session_id"], "kiro-session");
    let summary = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(["cockpit", "--once", "--json", "--db"])
        .arg(&database)
        .output()
        .unwrap();
    assert!(summary.status.success());
    let sessions: Value = serde_json::from_slice(&summary.stdout).unwrap();
    assert!(sessions["sessions"].as_array().unwrap().iter().any(|row| {
        row["session_id"] == "quiet-session" && row["lifecycle"]["state"] == "running"
    }));

    // A fresh Store and a fresh CLI process replay the same isolated history.
    drop(writer);
    assert_eq!(
        snapshot(&database, &["status"])["pending"],
        initial["pending"]
    );

    for (resolved_index, (source_name, session, reason)) in fixtures.into_iter().enumerate() {
        let source = ExtensionId::parse(source_name).unwrap();
        let mut resolved = lifecycle(&source, "resolved", "completed", None, 20);
        resolved.identity.session_id = Some(session.into());
        let mut writer = Store::open(&database).unwrap();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            Some(if source_name == "harness.codex" {
                "quiet-active"
            } else {
                "requested"
            }),
            "resolved",
            &[resolved],
        )
        .unwrap();
        drop(writer);
        let after_resolution = snapshot(&database, &["status"]);
        assert!(
            !after_resolution["pending"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["source_id"] == source_name && row["reason_code"] == reason),
            "resolution for {source_name} clears only its own request"
        );
        assert_eq!(
            after_resolution["pending"].as_array().unwrap().len(),
            1 - resolved_index
        );
        let replay = snapshot(&database, &["watch", "--once"]);
        assert_eq!(replay["pending"], after_resolution["pending"]);
    }
    let final_state = snapshot(&database, &["status"]);
    assert!(final_state["pending"].as_array().unwrap().is_empty());
    assert!(
        !database.with_extension("sqlite.workspace.sqlite").exists(),
        "the validation never writes the user's workspace history"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "Opt-in real PTY benchmark; requires Python 3"]
fn live_fixture_receipt_to_visible_roster_latency() {
    use std::io::Write;

    fn now_ns() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    const SAMPLES: usize = 24;
    let scratch = Scratch::new();
    let database = scratch.0.join("live-timing.sqlite");
    let source = ExtensionId::parse("harness.codex").unwrap();
    let mut writer = Store::open(&database).unwrap();
    let initial = lifecycle(&source, "initial", "running", None, now_ns());
    ObservationStore::commit(&mut writer, source.as_str(), None, "initial", &[initial]).unwrap();

    let mut pty = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../scripts/pty_render_capture.py"
        ))
        .arg(env!("CARGO_BIN_EXE_agenturm"))
        .arg(&database)
        .arg("Working")
        .env("HOME", &scratch.0)
        .env("XDG_CONFIG_HOME", &scratch.0)
        .env("XDG_STATE_HOME", &scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut commands = pty.stdin.take().unwrap();
    let mut replies = BufReader::new(pty.stdout.take().unwrap());
    let mut line = String::new();
    replies.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "ready");

    let mut latency_ms = Vec::new();
    let mut ingest_us = Vec::new();
    let mut previous = String::from("initial");
    for sample in 0..SAMPLES {
        if sample > 0 {
            // Close the prior request before emitting a distinct one. The
            // intermediate Working state also makes each target marker a
            // contiguous set of changed terminal cells in Ratatui output.
            let event = format!("resolved-fixture-{sample:02}");
            let resolved = lifecycle(&source, &event, "running", None, now_ns());
            ObservationStore::commit(
                &mut writer,
                source.as_str(),
                Some(&previous),
                &event,
                &[resolved],
            )
            .unwrap();
            writeln!(commands, "{} Working", now_ns()).unwrap();
            line.clear();
            assert_ne!(
                replies.read_line(&mut line).unwrap(),
                0,
                "missing resolution frame"
            );
            previous = event;
        }
        let (reason, marker) = if sample % 2 == 0 {
            ("codex_approval_request", "Approval")
        } else {
            ("codex_user_input_request", "Input")
        };
        let event = format!("live-fixture-{sample:02}");
        let emitted_ns = now_ns();
        let pending = lifecycle(&source, &event, "paused", Some(reason), emitted_ns);
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            Some(&previous),
            &event,
            &[pending],
        )
        .unwrap();
        let receipt_ns = now_ns();
        ingest_us.push(receipt_ns.saturating_sub(emitted_ns) / 1_000);
        writeln!(commands, "{receipt_ns} {marker}").unwrap();
        line.clear();
        replies.read_line(&mut line).unwrap();
        latency_ms.push(
            line.trim()
                .parse::<u64>()
                .unwrap_or_else(|_| panic!("missing PTY sample {sample} for {marker}: {line:?}")),
        );
        previous = event;
    }
    drop(commands);
    assert!(pty.wait().unwrap().success());
    latency_ms.sort_unstable();
    ingest_us.sort_unstable();
    let p95 = (SAMPLES * 95).div_ceil(100) - 1;
    eprintln!(
        "Open PTY, synthetic local history, n={SAMPLES}: emit-to-receipt p95={} µs; receipt-to-visible p50={} ms, p95={} ms, max={} ms",
        ingest_us[p95],
        latency_ms[SAMPLES / 2],
        latency_ms[p95],
        latency_ms[SAMPLES - 1]
    );
}

#[test]
fn attention_rejects_missing_history_without_creating_state() {
    let scratch = Scratch::new();
    let missing = scratch.0.join("absent.sqlite");
    let output = attention(&missing, &["status"]).output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!missing.exists());
    assert_eq!(std::fs::read_dir(&scratch.0).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn desktop_attention_claims_only_fresh_exact_requests_once_across_processes() {
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let out = scratch.0.join("notified");
    let notifier = scratch.0.join("notify-send");
    std::fs::write(&notifier, b"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AGENTURM_TEST_NOTIFICATION_LOG\"\nexit \"$AGENTURM_TEST_NOTIFY_STATUS\"\n").unwrap();
    std::fs::set_permissions(&notifier, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut writer = Store::open(&database).unwrap();
    let source = ExtensionId::parse("harness.codex").unwrap();
    // A raw page can be partial while its recent native-clock window is complete.
    let inactive = ExtensionId::parse("harness.inactive").unwrap();
    let mut inactive_cursor = None;
    for batch in 0..5 {
        let rows = (0..1000)
            .map(|row| Observation {
                harness_id: inactive.clone(),
                event_id: format!("old-{batch}-{row}"),
                revision: 0,
                identity: ObservationIdentity::session("inactive"),
                observed_at_unix_ns: 1,
                kind: ObservationKind::SessionStarted,
            })
            .collect::<Vec<_>>();
        let next = batch.to_string();
        ObservationStore::commit(
            &mut writer,
            inactive.as_str(),
            inactive_cursor.as_deref(),
            &next,
            &rows,
        )
        .unwrap();
        inactive_cursor = Some(next);
    }
    let mut cursor: Option<String> = None;
    let mut commit = |offset: u64, turn: &str, time: u64, corroborated: bool, state: &str| {
        let base = format!("codex:fixture:{offset}");
        let mut paused = lifecycle(
            &source,
            &format!("{base}:lifecycle"),
            state,
            (state == "paused").then_some("codex_approval_request"),
            time,
        );
        paused.identity.turn_id = Some(turn.into());
        let mut records = vec![paused.clone()];
        if corroborated {
            records.push(Observation {
                event_id: format!("{base}:native-request"),
                kind: ObservationKind::NativeRequest(NativeRequest {
                    request_id: format!("{offset:064x}"),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Requested,
                }),
                ..paused
            });
        }
        let next = offset.to_string();
        ObservationStore::commit(
            &mut writer,
            source.as_str(),
            cursor.as_deref(),
            &next,
            &records,
        )
        .unwrap();
        cursor = Some(next);
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    };
    let poll = |status: &str| {
        let output = attention(&database, &["watch", "--once", "--desktop"])
            .env("PATH", &scratch.0)
            .env("AGENTURM_TEST_NOTIFICATION_LOG", &out)
            .env("AGENTURM_TEST_NOTIFY_STATUS", status)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let state = scratch.0.join("history.sqlite.desktop-attention.sqlite");
    commit(1, "initial-turn", now(), true, "paused");
    assert_eq!(snapshot(&database, &["watch", "--once"])["partial"], true);
    assert!(!state.exists());
    assert!(poll("0")["desktop_delivery"].is_null());
    assert!(state.exists());
    assert_eq!(
        std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!out.exists());

    commit(2, "backfilled-turn", 1, true, "paused");
    assert!(poll("0")["desktop_delivery"].is_null());
    assert!(!out.exists());
    commit(3, "unverified-turn", now(), false, "paused");
    assert_eq!(poll("0")["desktop_delivery"], "deferred_source_clock");
    assert!(!out.exists());
    commit(4, "unverified-turn", now(), false, "completed");
    commit(5, "actual-turn", now(), true, "paused");
    assert_eq!(poll("0")["desktop_delivery"], "delivered");
    assert!(poll("0")["desktop_delivery"].is_null());
    commit(6, "seen-turn", now(), true, "paused");
    let ledger = WorkspaceLedger::open(&database).unwrap();
    let anchor = WorkspaceAnchor {
        harness_id: source.clone(),
        session_id: "session".into(),
        worker_id: None,
        turn_id: Some("seen-turn".into()),
    };
    assert!(
        ledger
            .mark_request_seen(&anchor, "codex:fixture:6:lifecycle", 0)
            .unwrap()
    );
    assert!(poll("0")["desktop_delivery"].is_null());
    commit(7, "failed-delivery-turn", now(), true, "paused");
    assert_eq!(poll("1")["desktop_delivery"], "failed");
    assert!(poll("0")["desktop_delivery"].is_null());
    let output = std::fs::read_to_string(out).unwrap();
    assert_eq!(output.lines().count(), 2);
    for line in output.lines() {
        assert_eq!(
            line,
            "--app-name=Agenturm -- Agenturm attention 1 recorded attention request(s). Open Agenturm to inspect and respond in your agent terminal."
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn workflow_policy_delivers_only_proven_native_threshold_crossings() {
    use agenturm_kernel::native_attention::{
        NativeAttentionCapture, NativeAttentionKind, NativeAttentionScope,
    };
    use agenturm_kernel::workflow_notifications::{
        WorkflowNotificationAuthority, WorkflowPolicyChange, WorkflowThresholds,
    };
    use agenturm_kernel::{NativeCostBasis, ObservationQuery, ReportedCost};
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new();
    let database = scratch.0.join("history.sqlite");
    let log = scratch.0.join("notification-argv");
    let notifier = scratch.0.join("notify-send");
    std::fs::write(&notifier, b"#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AGENTURM_TEST_NOTIFICATION_LOG\"\nexit \"$AGENTURM_TEST_NOTIFY_STATUS\"\n").unwrap();
    std::fs::set_permissions(&notifier, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut writer = Store::open(&database).unwrap();
    let ledger = WorkspaceLedger::open(&database).unwrap();
    let source = ExtensionId::parse("harness.codex").unwrap();
    let bridge = ExtensionId::parse("otlp.fixture-clock").unwrap();
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    };
    let point = |store: &Store| WorkflowNotificationAuthority {
        history_identity: store.history_identity().unwrap(),
        snapshot_id: store
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id,
    };
    let notify_poll = |exit: &str| {
        let result = attention(&database, &["watch", "--once", "--desktop"])
            .env("PATH", &scratch.0)
            .env("AGENTURM_TEST_NOTIFICATION_LOG", &log)
            .env("AGENTURM_TEST_NOTIFY_STATUS", exit)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let budget_rows = |event: &str, amount, at| {
        let base = lifecycle(&source, event, "running", None, at);
        let cost_id = format!("{event}:cost");
        let mut cost_identity = base.identity.clone();
        cost_identity.operation_id = Some(event.into());
        [
            Observation {
                kind: ObservationKind::Message {
                    role: "assistant".into(),
                },
                ..base.clone()
            },
            Observation {
                identity: cost_identity,
                event_id: cost_id,
                kind: ObservationKind::ReportedCost(
                    ReportedCost::native_amount(
                        "USD",
                        NativeCostBasis::ProviderReported,
                        &serde_json::value::RawValue::from_string(format!("0.{amount:09}"))
                            .unwrap(),
                    )
                    .unwrap(),
                ),
                ..base.clone()
            },
            Observation {
                event_id: format!("{event}:usage"),
                kind: ObservationKind::Usage {
                    input_tokens: Some(amount),
                    output_tokens: Some(0),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    total_tokens: None,
                },
                ..base
            },
        ]
    };
    let start_bridge = |store: &mut Store, turn: &str, sender: u64| {
        let capture = NativeAttentionCapture {
            history_binding: store.history_identity().unwrap(),
            scope: NativeAttentionScope {
                source_id: source.as_str().into(),
                session_id: "session".into(),
                turn_id: turn.into(),
                worker_id: None,
            },
            sender_id: format!("{sender:032x}"),
            event_id: "start".into(),
            sequence: 1,
            kind: NativeAttentionKind::TurnStarted,
            request_id: None,
            source_time_unix_ns: None,
        };
        store
            .admit_native_attention(&bridge, &capture, None)
            .unwrap();
    };
    let started = lifecycle(&source, "running", "running", None, now());
    let mut initial = vec![started];
    initial.extend(budget_rows("message-zero", 0, now()));
    ObservationStore::commit(&mut writer, source.as_str(), None, "first", &initial).unwrap();
    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            0,
            now(),
            WorkflowPolicyChange::SetThresholds(WorkflowThresholds {
                tokens: 10,
                usd_nanos: 100,
                duration_ns: 0,
            }),
            || Ok(()),
        )
        .unwrap();
    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            1,
            now(),
            WorkflowPolicyChange::SetDesktop(true),
            || Ok(()),
        )
        .unwrap();
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert!(!log.exists());
    start_bridge(&mut writer, "turn", 1);
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert!(!log.exists());
    let above = budget_rows("message-above", 200, now());
    ObservationStore::commit(&mut writer, source.as_str(), Some("first"), "above", &above).unwrap();
    assert_eq!(notify_poll("1")["desktop_delivery"], "failed");
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "--app-name=Agenturm -- Agenturm attention 2 recorded attention item(s). Open Agenturm Workflow to inspect.\n"
    );

    ledger
        .change_workflow_notification_policy(
            &point(&writer),
            2,
            now(),
            WorkflowPolicyChange::SetThresholds(WorkflowThresholds {
                tokens: 0,
                usd_nanos: 0,
                duration_ns: 2_000_000_000,
            }),
            || Ok(()),
        )
        .unwrap();
    let old = lifecycle(&source, "done", "completed", None, now());
    let mut running = lifecycle(&source, "timed-running", "running", None, now());
    running.identity.turn_id = Some("timed".into());
    ObservationStore::commit(
        &mut writer,
        source.as_str(),
        Some("above"),
        "timed",
        &[old, running],
    )
    .unwrap();
    start_bridge(&mut writer, "timed", 2);
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    std::thread::sleep(Duration::from_millis(2_025));
    assert_eq!(notify_poll("0")["desktop_delivery"], "delivered");
    assert!(notify_poll("0")["desktop_delivery"].is_null());
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().last(),
        Some(
            "--app-name=Agenturm -- Agenturm attention 1 recorded attention item(s). Open Agenturm Workflow to inspect."
        )
    );
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
}

fn lifecycle(
    source: &ExtensionId,
    event: &str,
    state: &str,
    reason: Option<&str>,
    timestamp: u64,
) -> Observation {
    let mut identity = ObservationIdentity::session("session");
    identity.turn_id = Some("turn".into());
    Observation {
        harness_id: source.clone(),
        event_id: event.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: timestamp,
        kind: ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason.map(str::to_owned),
        },
    }
}

fn attention(database: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .arg("attention")
        .args(args)
        .arg("--db")
        .arg(database);
    command
}

fn next_json(reader: &mut impl BufRead) -> Value {
    let mut line = String::new();
    assert_ne!(
        reader.read_line(&mut line).unwrap(),
        0,
        "expected attention notification"
    );
    serde_json::from_str(&line).unwrap()
}

fn snapshot(database: &Path, args: &[&str]) -> Value {
    let output = attention(database, args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agenturm-attention-test-{}-{nonce}",
            std::process::id(),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
