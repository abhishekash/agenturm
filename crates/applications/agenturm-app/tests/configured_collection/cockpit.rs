use super::{
    cockpit_pty::Cockpit, collect_once, standalone_collection_config, temporary_directory,
};
use agenturm_store::{
    ObservationBatch, ObservationIdentity, ObservationKind, Store, StoredObservation, StoredScope,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const APP: &str = env!("CARGO_BIN_EXE_agenturm");
// The bundled four-session release story asserts these same rendered facts,
// independent of provider labels and native event IDs.
const AUTHORITY_UNKNOWN: &str = "Allowed now: unknown · no authoritative snapshot";
const EXECUTION_SUCCEEDED: &str = "Execution succeeded";
const DECISION_LINK: &str = "Exact decision link recorded";
const NO_HANDOFF: &[&str] = &[
    "locate terminal",
    "copy resume",
    "Open Agent session",
    "Open this session",
];

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn runtime_path(name: &str) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| panic!("set {name} to an absolute path"));
    let path = Path::new(&value);
    assert!(
        path.is_absolute() && path.is_file(),
        "invalid {name}: {value}"
    );
    value
}

fn wait_for_cursor(db: &Path, source: &str, cursor: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let observed = Store::open_read_only(db)
            .unwrap()
            .source_cursor(source)
            .unwrap();
        if observed.as_deref() == Some(cursor) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{source}: expected {cursor}, got {observed:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn approval_is_pending(db: &Path, source: &str) -> bool {
    let output = Command::new(APP)
        .args(["attention", "status", "--db"])
        .arg(db)
        .output()
        .expect("read CLI attention status");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: Value = serde_json::from_slice(&output.stdout).expect("attention status JSON");
    assert_eq!(status["partial"], false, "{status}");
    let pending = status["pending"].as_array().unwrap();
    assert!(
        pending
            .iter()
            .any(|row| row["source_id"] == source && row["event_id"] == "e-c073"),
        "unrelated worker input must remain pending: {status}"
    );
    pending.iter().any(|row| {
        row["source_id"] == source
            && row["event_id"] == "e-f7e8"
            && row["reason_code"] == "native_approval_request"
    })
}

#[test]
#[ignore = "requires AGENTURM_TEST_PYTHON (with pyte), AGENTURM_RUNTIME_PLUGIN_HOST, and AGENTURM_RUNTIME_STANDALONE_ADAPTER, all absolute"]
fn standalone_configured_cockpit_release_story() {
    runtime_path("AGENTURM_TEST_PYTHON");
    let host = runtime_path("AGENTURM_RUNTIME_PLUGIN_HOST");
    let adapter = runtime_path("AGENTURM_RUNTIME_STANDALONE_ADAPTER");
    for (source, with_decision) in [("fixture.4d9a", true), ("fixture.391e", false)] {
        run_story(source, with_decision, &host, &adapter);
    }
}

fn run_story(source: &str, with_decision: bool, host: &str, adapter: &str) {
    // Isolate the two runs so their similarly named approvals cannot select or
    // refresh one another. Bootstrap with the CLI, then let the open cockpit's
    // normal configured collector admit each subsequent source stage.
    let home = Scratch(temporary_directory());
    let state = home.0.join(".local/state/agenturm-rust");
    let fixture = home.0.join("fixture");
    // The fixture's default clock is fixed for protocol tests. Anchor this
    // calendar-sensitive story when publishing each stage so even a run
    // crossing local midnight completes on the date it is observed.
    let dated = |stage: &str| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{stage}@{}", now.saturating_sub(243_000_000_000))
    };
    let waiting = dated("observability=waiting");
    let config = standalone_collection_config(
        &fixture,
        host,
        adapter,
        "agenturm-observations/1",
        &[(source, &waiting)],
    );
    fs::create_dir_all(&state).expect("create isolated state directory");
    fs::rename(fixture.join("plugins.json"), state.join("plugins.json"))
        .expect("install standalone catalog next to live config");
    let config_used_by_cockpit = state.join("live-sources.json");
    fs::rename(config, &config_used_by_cockpit).expect("install live collection config");
    let db = state.join("history.sqlite");
    let output = collect_once(&config_used_by_cockpit, &db);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(&format!("{source}: committed 8 observation(s)")),
        "{stdout}"
    );
    assert!(stdout.contains("ACK sent=true"), "{stdout}");
    assert!(approval_is_pending(&db, source));

    let stage = |next: &str, cursor: &str| {
        let stage = if with_decision {
            format!("observability={next}")
        } else {
            format!("observability={next}-without-decision")
        };
        let staged = fixture.join("next-stage");
        fs::write(&staged, dated(&stage)).expect("write next fixture stage");
        fs::rename(staged, fixture.join(source)).expect("publish fixture stage atomically");
        wait_for_cursor(&db, source, cursor);
    };

    let mut cockpit = Cockpit::launch_classic(APP, &home.0, None, 132, 38);
    cockpit.wait(&["Enable local OpenTelemetry tracing"], &[]);
    cockpit.key("S");
    cockpit.wait(&["Agents"], &["Local tracing"]);
    cockpit.key(":");
    cockpit.key("Home");
    cockpit.wait(&["Open requests, recent results and recorded work"], &[]);
    cockpit.key("\r");
    cockpit.wait(
        &[
            "Working",
            "› File operation succeeded",
            "Needs you",
            "Input requested",
        ],
        &[],
    );
    cockpit.key("j");
    cockpit.wait(&["› Approval requested"], &[]);
    cockpit.key("\r");
    cockpit.wait(
        &[
            "Agenturm / Request",
            "Approval requested",
            "Awaiting response",
            "g permission history",
        ],
        NO_HANDOFF,
    );
    cockpit.key("l");
    cockpit.key("c");
    cockpit.wait(&["Agenturm / Request", "Awaiting response"], NO_HANDOFF);
    cockpit.resize(112, 28);
    cockpit.key_until(
        "g",
        &["Permission history", AUTHORITY_UNKNOWN, "Request observed"],
        &["Decision", EXECUTION_SUCCEEDED],
        12,
    );

    stage("resumed", "c-77f3");
    assert_eq!(approval_is_pending(&db, source), !with_decision);
    if with_decision {
        cockpit.wait(&["Permission history", "Decision"], &[EXECUTION_SUCCEEDED]);
        cockpit.key("j");
        let timeline = cockpit.wait(&["› Decision", AUTHORITY_UNKNOWN], &[EXECUTION_SUCCEEDED]);
        assert!(
            timeline.lines().any(|row| row.starts_with("› Decision")
                && row.contains("Allowed · shell · cargo test -p billing · once")),
            "{timeline}"
        );
        cockpit.key("\r");
        cockpit.wait(
            &[
                "Permission event · pinned",
                "Capability · shell",
                "Target · cargo test -p billing",
                "Scope · once",
                "Origin · User",
                "Exact request link recorded",
                AUTHORITY_UNKNOWN,
            ],
            &[EXECUTION_SUCCEEDED],
        );
        cockpit.key("\x1b");
        cockpit.wait(&["Permission history", "Decision"], &[EXECUTION_SUCCEEDED]);
    }
    // A running lifecycle fact alone must not resolve the request, grant
    // authority, or manufacture an execution result.
    cockpit.key("\x1b");
    cockpit.wait(
        &[
            "Agenturm / Request",
            if with_decision {
                "Working · request closed"
            } else {
                "Awaiting response"
            },
        ],
        NO_HANDOFF,
    );
    let absent: &[&str] = if with_decision {
        &[EXECUTION_SUCCEEDED]
    } else {
        &["Decision", EXECUTION_SUCCEEDED]
    };
    cockpit.key_until(
        "g",
        &["Permission history", "Request observed", AUTHORITY_UNKNOWN],
        absent,
        12,
    );

    stage("completed", "c-139a");
    assert!(!approval_is_pending(&db, source));
    inspect_outcome(&mut cockpit, with_decision);
    cockpit.key("\x1b");
    cockpit.wait(
        &["Permission history", EXECUTION_SUCCEEDED],
        if with_decision { &[] } else { &["Decision"] },
    );
    cockpit.key("\x1b");
    cockpit.wait(
        &["Agenturm / Request", "request closed"],
        &["Awaiting response"],
    );
    cockpit.key("\x1b");
    let home = cockpit.wait(
        &["For review", "No check recorded"],
        &["Approval requested"],
    );
    assert!(
        home.lines()
            .any(|row| row.starts_with('›') && row.contains("No check recorded")),
        "Home did not follow the resolved request to its review:\n{home}"
    );
    cockpit.key("\r");
    cockpit.wait(&["Enter evidence", "g permissions"], &[]);
    cockpit.key("g");
    inspect_outcome(&mut cockpit, with_decision);
}

fn inspect_outcome(cockpit: &mut Cockpit, with_decision: bool) {
    cockpit.wait(
        &[
            "Permission history",
            "Request observed",
            "Outcome",
            EXECUTION_SUCCEEDED,
            AUTHORITY_UNKNOWN,
        ],
        if with_decision { &[] } else { &["Decision"] },
    );
    cockpit.key("\x1b[F");
    cockpit.wait(&["› Outcome", EXECUTION_SUCCEEDED], &[]);
    cockpit.key("\r");
    let mut facts = vec![
        "Permission event · pinned",
        EXECUTION_SUCCEEDED,
        "Exact request link recorded",
        AUTHORITY_UNKNOWN,
    ];
    if with_decision {
        facts.push(DECISION_LINK);
    }
    cockpit.wait(&facts, if with_decision { &[] } else { &[DECISION_LINK] });
}

#[test]
#[ignore = "requires AGENTURM_TEST_PYTHON with pyte"]
fn first_live_launch_offers_tracing_then_lists_detected_harnesses() {
    runtime_path("AGENTURM_TEST_PYTHON");
    let home = Scratch(temporary_directory());
    let pi = home.0.join(".pi/agent");
    fs::create_dir_all(&pi).unwrap();
    fs::write(pi.join("settings.json"), "{}").unwrap();
    let offer = "Enable local OpenTelemetry tracing";
    let mut screen = Cockpit::launch_classic(APP, &home.0, None, 100, 28);
    screen.wait(&[offer], &[]);
    screen.key("j");
    screen.wait(&[offer], &[]);
    // A click outside the centered dialog must not answer the tracing question.
    screen.key("\x1b[<0;1;1M\x1b[<0;1;1m");
    screen.wait(&[offer], &[]);
    screen.key("\x1b");
    screen.wait(&["Agents"], &[offer]);
    drop(screen);
    let mut screen = Cockpit::launch_classic(APP, &home.0, None, 60, 18);
    screen.wait(&[offer], &[]);
    screen.key("E");
    screen.wait(&["Choose harnesses for local traces", "Pi"], &[offer]);
    screen.key("\x1b");
    drop(screen);

    let mut screen = Cockpit::launch_classic(APP, &home.0, None, 100, 28);
    screen.wait(&[offer], &[]);
    screen.key("S");
    screen.wait(&["Agents"], &[offer]);
    assert!(
        home.0
            .join(".local/state/agenturm-rust/tracing-onboarding-v1")
            .exists()
    );
    drop(screen);
    let mut screen = Cockpit::launch_classic(APP, &home.0, None, 100, 28);
    screen.wait(&["Agents"], &[offer]);
    screen.key(":");
    screen.key("Manage local tracing");
    screen.key("\r");
    screen.wait(&["Choose harnesses for local traces", "Pi"], &[offer]);
    assert!(!pi.join("extensions/agenturm-tracing.ts").exists());
}

#[test]
#[ignore = "requires AGENTURM_TEST_PYTHON with pyte"]
fn saved_agents_open_while_an_older_writer_holds_the_history() {
    let home = Scratch(temporary_directory());
    let state = home.0.join(".local/state/agenturm-rust");
    fs::create_dir_all(&state).unwrap();
    let db = state.join("history.sqlite");
    let mut writer = Store::open_collector(&db).unwrap();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let event = |id: String, session: &str, observed_at_unix_ns, kind| StoredObservation {
        event_id: id,
        revision: 0,
        observed_at_unix_ns,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        kind,
    };
    let mut rows: Vec<_> = (0..1024)
        .map(|index| {
            event(
                format!("archived-{index}"),
                "archived-session",
                1,
                ObservationKind::SessionStarted,
            )
        })
        .collect();
    rows.push(event(
        "recent".into(),
        "recent-session",
        timestamp,
        ObservationKind::Tool {
            category: "shell".into(),
            result: "succeeded".into(),
        },
    ));
    writer
        .commit_batch(
            &ObservationBatch::new_deterministic("harness.fixture", None, "first", rows).unwrap(),
        )
        .unwrap();
    // Keep the collector lease held so the cockpit cannot migrate the store.
    let schema = rusqlite::Connection::open(&db).unwrap();
    schema
        .execute_batch(
            "DROP INDEX agenturm_source_gaps;
             DROP INDEX agenturm_worker_lifecycles_by_session;
             PRAGMA user_version=33;",
        )
        .unwrap();
    let mut screen = Cockpit::launch_classic(APP, &home.0, None, 132, 38);
    screen.wait(&["Enable local OpenTelemetry tracing"], &[]);
    screen.key("S");
    screen.wait(
        &[
            "2 shown",
            "Shell command succeeded",
            "Some run states are unavailable",
        ],
        &["Loading session evidence", "Refreshing…"],
    );
    screen.key_until(
        "\r",
        &["Overview", "Outstanding risk"],
        &["Loading session evidence"],
        12,
    );
    assert_eq!(
        schema
            .pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
            .unwrap(),
        33
    );
    drop(screen);
    drop(writer);
}
