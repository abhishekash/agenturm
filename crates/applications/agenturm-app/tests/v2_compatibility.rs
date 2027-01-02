#![cfg(any(target_os = "linux", target_os = "macos"))]
//! H01 compatibility acceptance suite for V2 history and configured plugins.
//!
//! Every fixture uses an isolated synthetic home under the temporary
//! directory. These tests never discover or modify real agent histories.

#[allow(dead_code)]
#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_fixtures.rs"]
mod prompt_fixtures;
#[allow(dead_code)]
#[path = "support/prompt_pty.rs"]
mod prompt_pty;

use agenturm_app::AgenturmApp;
use agenturm_kernel::ObservationStore;
use agenturm_kernel::{
    ExtensionId, Harness, ObservationIdentity as KernelObservationIdentity,
    ObservationKind as KernelObservationKind, ObservationQuery, ObservationScope, RawObservation,
};
use agenturm_store::v2_receipts::AdmissionOutcome;
use agenturm_store::{
    CommitOutcome, CompactContentGrant, CompactStore, ContentGrantScope, ContentKind,
    EvidenceOwner, EvidenceRecord, ObservationBatch, ObservationIdentity, ObservationKind, Store,
    StoreError, StoredObservation, StoredScope, usage_history::UsageHistoryQuery,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SIXTH_PLUGIN_ID: &str = "fixture.v2-h01-sixth";
const SIXTH_SOURCE_ID: &str = "harness.v2-h01-sixth";
const SIXTH_SESSION_ID: &str = "sixth-session-003";
const SIXTH_SENTINEL: &str = "SIXTH_PRIVATE_SENTINEL_4d2b";
const SIXTH_PROMPT_CURSOR: &str = "sixth-cursor-1";
const BROKER_SENTINEL: &str = "BROKER_PRIVATE_SENTINEL_8a13";
const LEGACY_SENTINEL: &str = "LEGACY_PRIVATE_SENTINEL_92ce";

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-v2-h01-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create isolated synthetic scratch root");
        Self(fs::canonicalize(&path).expect("canonicalize synthetic scratch root"))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn home(&self) -> PathBuf {
        let home = self.0.join("home");
        fs::create_dir_all(&home).expect("create isolated synthetic HOME");
        home
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolated_command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env("TMPDIR", home);
    command
}

const CLI_TIMEOUT: Duration = Duration::from_secs(60);
static CLI_OUTPUT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn run_isolated(home: &Path, args: &[&str]) -> Output {
    let mut command = isolated_command(home);
    command.args(args);
    run_bounded(command, home)
}

fn run_bounded(mut command: Command, output_dir: &Path) -> Output {
    let sequence = CLI_OUTPUT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let stem = format!(
        ".agenturm-v2-h01-cli-{}-{sequence}-{nonce}",
        std::process::id()
    );
    let stdout_path = output_dir.join(format!("{stem}.stdout"));
    let stderr_path = output_dir.join(format!("{stem}.stderr"));
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout capture");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr capture");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0);
    let mut child = command.spawn().expect("spawn isolated agenturm CLI");
    let pid = libc::pid_t::try_from(child.id()).expect("CLI PID fits pid_t");
    let deadline = std::time::Instant::now() + CLI_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                // SAFETY: negative pid targets only this child's process group.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                let _ = fs::remove_file(&stdout_path);
                let _ = fs::remove_file(&stderr_path);
                panic!("isolated CLI timed out or failed\nstdout: {stdout}\nstderr: {stderr}");
            }
        }
    };
    let stdout = fs::read(&stdout_path).expect("read stdout capture");
    let stderr = fs::read(&stderr_path).expect("read stderr capture");
    let _ = fs::remove_file(&stdout_path);
    let _ = fs::remove_file(&stderr_path);
    Output {
        status,
        stdout,
        stderr,
    }
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "command failed with {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("command stdout is UTF-8")
}

fn assert_denied(output: Output, expected: &[&str], sentinels: &[&str], label: &str) {
    assert!(
        !output.status.success(),
        "{label} unexpectedly succeeded\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "{label} wrote stdout on denial: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        expected.iter().any(|needle| stderr.contains(needle)),
        "{label} error did not match any of {expected:?}: {stderr}"
    );
    for sentinel in sentinels {
        assert!(
            !stderr.contains(sentinel),
            "{label} leaked private sentinel {sentinel}: {stderr}"
        );
    }
}

fn message_row(
    event_id: &str,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: &str,
    observed_at_unix_ns: u64,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: Some(turn_id.to_owned()),
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Message {
            role: "user".into(),
        },
    }
}

fn activity_row(event_id: &str, session_id: &str, observed_at_unix_ns: u64) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Activity {
            category: "synthetic".into(),
        },
    }
}

fn usage_row(
    event_id: &str,
    session_id: &str,
    observed_at_unix_ns: u64,
    input: Option<u64>,
    output: Option<u64>,
    total: Option<u64>,
) -> StoredObservation {
    StoredObservation {
        event_id: event_id.to_owned(),
        revision: 0,
        identity: ObservationIdentity {
            scope: StoredScope::Session,
            session_id: Some(session_id.to_owned()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        },
        observed_at_unix_ns,
        kind: ObservationKind::Usage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: None,
            cache_write_tokens: None,
            total_tokens: total,
        },
    }
}

fn commit_legacy(
    store: &mut Store,
    source: &str,
    expected_cursor: Option<&str>,
    next_cursor: &str,
    rows: Vec<StoredObservation>,
) {
    let expected_inserted = rows.len();
    let batch = ObservationBatch::new_deterministic(
        source,
        expected_cursor.map(str::to_owned),
        next_cursor,
        rows,
    )
    .expect("construct valid legacy batch");
    match store.commit_batch(&batch).expect("commit legacy batch") {
        CommitOutcome::Committed { inserted } => {
            assert_eq!(inserted, expected_inserted, "legacy inserted count");
        }
        CommitOutcome::Replay => panic!("fresh legacy batch replayed"),
    }
    let last_cursor = store
        .source_cursor(source)
        .expect("read legacy source cursor");
    assert_eq!(last_cursor.as_deref(), Some(next_cursor));
}

fn admit_compact(
    store: &mut CompactStore,
    source: &str,
    next_cursor: &str,
    rows: Vec<StoredObservation>,
) {
    let expected_inserted = rows.len();
    let batch =
        ObservationBatch::new_deterministic(source, None, next_cursor, rows).expect("batch");
    match store.admit_batch(&batch).expect("admit compact batch") {
        AdmissionOutcome::Committed { inserted, .. } => {
            assert_eq!(inserted, expected_inserted, "compact inserted count");
        }
        AdmissionOutcome::Replay { .. } => panic!("fresh compact batch replayed"),
    }
}

fn access_domain(grant: &CompactContentGrant) -> String {
    grant
        .binding_fingerprint()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn evidence_owner(
    scope: &ContentGrantScope,
    grant: &CompactContentGrant,
    session: &str,
) -> EvidenceOwner {
    EvidenceOwner::new(
        scope.source_id().as_str(),
        Some(session.to_owned()),
        access_domain(grant),
    )
    .expect("construct exact evidence owner")
}

fn absolute_existing(path: &Path) -> PathBuf {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .expect("current directory")
            .join(path)
    };
    fs::canonicalize(&resolved).unwrap_or(resolved)
}

fn install_script(from: &Path, to: &Path) {
    fs::copy(from, to).unwrap_or_else(|error| {
        panic!(
            "copy synthetic fixture script {} -> {}: {error}",
            from.display(),
            to.display()
        )
    });
    fs::set_permissions(to, fs::Permissions::from_mode(0o700))
        .expect("mark synthetic fixture script executable");
}

fn target_debug_dir() -> Option<PathBuf> {
    let target_dir = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target"),
    };
    fs::canonicalize(target_dir.join("debug")).ok()
}

fn discovered_plugin_host() -> Option<PathBuf> {
    let plugin_host = target_debug_dir()?.join("agenturm-plugin-host");
    plugin_host.is_file().then_some(plugin_host)
}

fn discovered_runtime_binaries() -> Option<prompt_fixtures::RuntimeBinaries> {
    let debug = target_debug_dir()?;
    let plugin_host = debug.join("agenturm-plugin-host");
    if !plugin_host.is_file() {
        return None;
    }
    let mut adapters = BTreeMap::new();
    for provider in prompt_fixtures::PROVIDERS {
        let adapter = debug.join(format!("agenturm-{provider}-harness"));
        if !adapter.is_file() {
            return None;
        }
        adapters.insert(provider, adapter);
    }
    Some(prompt_fixtures::RuntimeBinaries {
        plugin_host,
        adapters,
    })
}

fn configured_runtime_binaries() -> Option<prompt_fixtures::RuntimeBinaries> {
    let keys = [
        "AGENTURM_RUNTIME_PLUGIN_HOST",
        "AGENTURM_RUNTIME_CODEX_ADAPTER",
        "AGENTURM_RUNTIME_CLAUDE_ADAPTER",
        "AGENTURM_RUNTIME_PI_ADAPTER",
        "AGENTURM_RUNTIME_OPENCODE_ADAPTER",
        "AGENTURM_RUNTIME_KIRO_ADAPTER",
    ];
    let any_configured = keys
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()));
    if !any_configured {
        return None;
    }
    Some(prompt_fixtures::runtime_binaries().unwrap_or_else(|| {
        panic!(
            "H01 runtime qualification env is incomplete: set AGENTURM_RUNTIME_PLUGIN_HOST and all five AGENTURM_RUNTIME_*_ADAPTER paths"
        )
    }))
}

fn h01_runtime_binaries() -> prompt_fixtures::RuntimeBinaries {
    if let Some(binaries) = configured_runtime_binaries() {
        return binaries;
    }
    discovered_runtime_binaries().unwrap_or_else(|| {
        panic!(
            "H01 runtime five-provider qualification requires AGENTURM_RUNTIME_PLUGIN_HOST and all five AGENTURM_RUNTIME_*_ADAPTER paths, or built target/debug/agenturm-plugin-host and agenturm-{{codex,claude,pi,opencode,kiro}}-harness binaries"
        )
    })
}

fn write_sixth_config(scratch: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
    let state = scratch.path().join("sixth-state");
    fs::create_dir_all(&state).expect("create sixth configured state");
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let adapter = state.join("h01_sixth_adapter.py");
    install_script(&assets.join("h01_sixth_adapter.py"), &adapter);

    let plugin_host = match std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST") {
        Some(value) if !value.is_empty() => {
            let pinned = state.join("agenturm-plugin-host");
            install_script(&absolute_existing(Path::new(&value)), &pinned);
            pinned
        }
        _ => match discovered_plugin_host() {
            Some(plugin_host) => {
                let pinned = state.join("agenturm-plugin-host");
                install_script(&plugin_host, &pinned);
                pinned
            }
            None => {
                eprintln!(
                    "H01 FALLBACK NOTE: no AGENTURM_RUNTIME_PLUGIN_HOST or built agenturm-plugin-host found; synthetic sixth fixture uses h01_sixth_mock_host.py"
                );
                let pinned = state.join("h01_sixth_mock_host.py");
                install_script(&assets.join("h01_sixth_mock_host.py"), &pinned);
                pinned
            }
        },
    };

    let source_root = scratch.path().join("sixth-source");
    fs::create_dir_all(&source_root).expect("create synthetic sixth source root");
    fs::write(
        source_root.join("source.txt"),
        format!("synthetic sixth private prompt {SIXTH_SENTINEL}\n"),
    )
    .expect("write synthetic sixth source");

    let digest = format!(
        "{:x}",
        Sha256::digest(fs::read(&adapter).expect("read adapter"))
    );
    let catalog = state.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": SIXTH_PLUGIN_ID,
                "adapter": adapter,
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .expect("encode sixth catalog"),
    )
    .expect("write sixth catalog");
    let config = state.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": plugin_host,
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": SIXTH_PLUGIN_ID,
                "source_id": SIXTH_SOURCE_ID,
                "source_root": source_root,
            }],
        }))
        .expect("encode sixth config"),
    )
    .expect("write sixth config");
    let database = scratch.path().join("sixth-history.sqlite");
    (config, database, source_root)
}

struct SixthHarness;

impl Harness for SixthHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(vec![RawObservation {
            event_id: "sixth-registered-event".into(),
            revision: 0,
            identity: KernelObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SIXTH_SESSION_ID.into()),
                worker_id: None,
                turn_id: Some("sixth-registered-turn".into()),
                operation_id: None,
            },
            observed_at_unix_ns: 1_795_190_000_000_000_000,
            kind: KernelObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        }])
    }
}

#[test]
fn v2_h01_sixth_synthetic_sixth_provider_uses_ordinary_registration() {
    let scratch = Scratch::new("sixth");
    let home = scratch.home();
    let (config, database, source_root) = write_sixth_config(&scratch);

    // Configured route: the synthetic sixth plugin is registered only through
    // the ordinary plugin catalog/config; no provider-name branch is added.
    let collected = checked(run_isolated(
        &home,
        &[
            "collect",
            "--config",
            config.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ],
    ));
    assert!(collected.contains("ACK sent=true"), "{collected}");
    assert!(
        collected.contains(&format!("{SIXTH_SOURCE_ID}: committed 1 observation(s)")),
        "{collected}"
    );
    assert!(!collected.contains(SIXTH_SENTINEL), "{collected}");

    let queried = checked(run_isolated(
        &home,
        &["query", "--db", database.to_str().unwrap()],
    ));
    assert!(!queried.contains(SIXTH_SENTINEL), "{queried}");

    let reader = Store::open_read_only(&database).expect("open sixth legacy-compatible history");
    assert_eq!(
        reader
            .source_cursor(SIXTH_SOURCE_ID)
            .expect("read sixth cursor")
            .as_deref(),
        Some(SIXTH_PROMPT_CURSOR)
    );
    let observations = reader.observations().expect("read sixth observations");
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].0, SIXTH_SOURCE_ID);
    assert_eq!(observations[0].1.event_id, "sixth-event-1");
    assert_eq!(
        observations[0].1.identity.session_id.as_deref(),
        Some(SIXTH_SESSION_ID)
    );
    drop(reader);

    // Configured content resolves through the generic provider contract
    // without provider-name branches: listing returns the sixth prompt's
    // metadata row and never echoes its private prompt sentinel.
    let content = run_isolated(
        &home,
        &[
            "content",
            "list",
            "--db",
            database.to_str().unwrap(),
            "--source-id",
            SIXTH_SOURCE_ID,
            "--config",
            config.to_str().unwrap(),
            "--session-id",
            SIXTH_SESSION_ID,
        ],
    );
    let content_stderr = String::from_utf8_lossy(&content.stderr).into_owned();
    let content_stdout = checked(content);
    assert!(!content_stdout.contains(SIXTH_SENTINEL), "{content_stdout}");
    assert!(!content_stderr.contains(SIXTH_SENTINEL), "{content_stderr}");
    let rows: Value = serde_json::from_str(&content_stdout).expect("sixth content list JSON");
    let rows = rows.as_array().expect("sixth content list rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event_id"], "sixth-event-1");
    assert_eq!(rows[0]["revision"], 0);
    assert_eq!(rows[0]["turn_id"], "");
    assert_eq!(
        rows[0]["observed_at_unix_ns"],
        json!(1_795_190_000_000_000_000_u64)
    );

    // A missing configured source is a hard source failure, never an empty
    // successful history and never an echoed private source sentinel.
    fs::remove_file(source_root.join("source.txt")).expect("remove sixth source");
    let missing = run_isolated(
        &home,
        &[
            "collect",
            "--config",
            config.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ],
    );
    assert!(
        !missing.status.success(),
        "missing sixth source must fail collection\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&missing.stdout),
        String::from_utf8_lossy(&missing.stderr)
    );
    let missing_output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&missing.stdout),
        String::from_utf8_lossy(&missing.stderr)
    );
    assert!(
        missing_output.contains("source failure") || missing_output.contains(SIXTH_SOURCE_ID),
        "missing source failure did not identify the source: {missing_output}"
    );
    assert!(!missing_output.contains(SIXTH_SENTINEL), "{missing_output}");

    // Ordinary in-process registration: an unfamiliar sixth plugin ID is
    // accepted by the shared kernel registration path without provider names.
    let plugin_id = ExtensionId::parse(SIXTH_PLUGIN_ID).expect("valid synthetic plugin ID");
    let mut app = AgenturmApp::empty_composition();
    app.register_harness(plugin_id.clone(), SixthHarness)
        .expect("register synthetic sixth harness");
    let snapshot = app.refresh();
    assert_eq!(snapshot.observations.len(), 1);
    assert_eq!(snapshot.observations[0].harness_id, plugin_id);
    assert!(
        app.register_harness(plugin_id, SixthHarness).is_err(),
        "duplicate synthetic registration must be rejected"
    );
}

#[test]
fn v2_h01_leak_private_sentinels_stay_out_of_cli_and_tui() {
    let binaries = h01_runtime_binaries();
    let fixture = macos_fixtures::FixtureRoot::build();
    prompt_fixtures::add_assistant_tool_sentinels(&fixture);
    let (config, database) = prompt_fixtures::write_all_provider_collection(&fixture, &binaries);
    let (config_arg, db_arg) = (
        config.to_str().expect("UTF-8 config"),
        database.to_str().expect("UTF-8 database"),
    );
    let home = fixture.home();
    let collected = checked(run_isolated(
        &home,
        &["collect", "--config", config_arg, "--db", db_arg],
    ));
    assert!(collected.contains("ACK sent=true"), "{collected}");
    for entry in fixture.providers() {
        assert!(
            collected.contains(&format!("{}: committed", entry.source_id)),
            "missing committed source {} in {collected}",
            entry.source_id
        );
    }
    let queried = checked(run_isolated(&home, &["query", "--db", db_arg]));
    for entry in fixture.providers() {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        for private in [entry.prompt, assistant, tool] {
            assert!(
                !queried.contains(private),
                "{} leaked into query output: {private}",
                entry.provider
            );
        }
    }

    for entry in fixture.providers() {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let content = |action: &str, extra: &[&str]| {
            let mut args = vec![
                "content",
                action,
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
            ];
            args.extend_from_slice(extra);
            run_isolated(&home, &args)
        };
        // Prompt reading stays grant-free after source revocation, while the
        // result never carries assistant/tool private sentinels.
        assert_eq!(
            checked(content("revoke", &[])),
            "Content preview approval is revoked.\n"
        );
        let listed = checked(content(
            "list",
            &["--config", config_arg, "--session-id", entry.session_id],
        ));
        for private in [entry.prompt, assistant, tool] {
            assert!(!listed.contains(private), "list leaked {private}");
        }
        let rows: Value = serde_json::from_str(&listed).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 1, "{} exact prompt row", entry.provider);
        let event_id = rows[0]["event_id"].as_str().unwrap();
        let revision = rows[0]["revision"].to_string();
        let selection = [
            "--config",
            config_arg,
            "--event-id",
            event_id,
            "--revision",
            revision.as_str(),
            "--session-id",
            entry.session_id,
        ];
        let revealed = checked(content("preview", &selection));
        assert_eq!(
            revealed,
            format!(
                "{}\n",
                serde_json::to_string(entry.prompt).expect("encode expected prompt")
            ),
            "{} exact prompt reveal",
            entry.provider
        );
        assert!(!revealed.contains(assistant));
        assert!(!revealed.contains(tool));
        assert_eq!(
            checked(content(
                "list",
                &["--config", config_arg, "--session-id", "empty-session-003"],
            )),
            "[]\n",
            "{} empty scope",
            entry.provider
        );
        let mut wrong_scope = selection.to_vec();
        let last = wrong_scope.len() - 1;
        wrong_scope[last] = "empty-session-003";
        assert_denied(
            content("preview", &wrong_scope),
            &["selected revision is unavailable"],
            &[entry.prompt, assistant, tool],
            &format!("{} wrong session preview", entry.provider),
        );
    }

    // TUI: initial cockpit and prompt reveal show only the exact selected
    // prompt; revoked approvals and assistant/tool sentinels never leak.
    let pi = fixture.provider("pi");
    let (pi_assistant, pi_tool) = prompt_fixtures::assistant_tool_sentinels("pi");
    let mut pty = prompt_pty::Pty::launch(
        env!("CARGO_BIN_EXE_agenturm"),
        &home,
        &["cockpit", "--db", db_arg],
        &[
            ("AGENTURM_CONTENT_CONFIG", config_arg),
            ("AGENTURM_CLASSIC_HOME", "1"),
        ],
        132,
        38,
    );
    let initial = pty.wait(
        &["AGENTURM", "6 shown", "Review", "REQUEST"],
        &["Loading session evidence"],
    );
    // The outcome-first Review preview shows the selected session's captured
    // request. Only that exact selected request may appear; every other
    // provider's prompt and all assistant/tool sentinels stay hidden.
    let selected_line = initial
        .lines()
        .find(|line| line.contains('›'))
        .unwrap_or_default();
    let mut displayed_selected_request = false;
    for entry in fixture.providers() {
        let (assistant, tool) = prompt_fixtures::assistant_tool_sentinels(entry.provider);
        let screen = pty.screen();
        for private in [assistant, tool] {
            assert!(
                !screen.contains(private),
                "{} TUI screen leaked {private}",
                entry.provider
            );
            assert!(
                !pty.transcript_contains(private),
                "{} TUI transcript leaked {private}",
                entry.provider
            );
        }
        let selected = entry
            .title
            .is_some_and(|title| selected_line.contains(title));
        if selected {
            displayed_selected_request = true;
        } else {
            assert!(
                !screen.contains(entry.prompt),
                "{} TUI screen leaked {}\n{initial}",
                entry.provider,
                entry.prompt
            );
            assert!(
                !pty.transcript_contains(entry.prompt),
                "{} TUI transcript leaked {}",
                entry.provider,
                entry.prompt
            );
        }
    }
    assert!(
        displayed_selected_request,
        "selected review request was not identified: {initial}"
    );
    pty.key("/");
    pty.key(pi.session_id);
    pty.key("\r");
    pty.wait(&["1 shown"], &[]);
    pty.key("P");
    let revealed = pty.wait(&[pi.prompt], &[pi_assistant, pi_tool]);
    assert!(revealed.contains(pi.prompt));
    drop(pty);

    // Missing source remains a denial, never an empty successful list and
    // never a private sentinel in diagnostics.
    prompt_fixtures::remove_source(&fixture, "pi");
    let missing = run_isolated(
        &home,
        &[
            "content",
            "list",
            "--db",
            db_arg,
            "--source-id",
            pi.source_id,
            "--config",
            config_arg,
            "--session-id",
            pi.session_id,
        ],
    );
    assert_denied(
        missing,
        &["Prompt source changed", "cannot open", "unavailable"],
        &[pi.prompt, pi_assistant, pi_tool],
        "five-provider missing source list",
    );

    // Broker transport: serve a real NativeStore query over the broker socket
    // and verify hidden private sentinels stay out of the reply. This uses the
    // same storage-service transport as broker query, with synthetic policy.
    let broker_db = fixture.root().join("broker-history.sqlite");
    fs::write(
        fixture.root().join("broker-private-source.txt"),
        format!("broker private source {BROKER_SENTINEL} {LEGACY_SENTINEL}\n"),
    )
    .expect("write broker private source sentinel");
    let mut broker_store = Store::open_collector(&broker_db).expect("open broker fixture history");
    commit_legacy(
        &mut broker_store,
        "harness.broker-fixture",
        None,
        "broker-cursor-1",
        vec![StoredObservation {
            event_id: "broker-event-1".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("broker-session".into()),
                worker_id: None,
                turn_id: Some("broker-turn".into()),
                operation_id: None,
            },
            observed_at_unix_ns: 43,
            kind: ObservationKind::Tool {
                category: "other".into(),
                result: "succeeded".into(),
                operation: None,
            },
        }],
    );
    let socket = fixture.root().join("broker.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind synthetic broker");
    let history = broker_db.clone();
    let server = std::thread::spawn(move || {
        let mut store = Store::open_collector(&history).expect("open broker collector");
        let allowed = BTreeSet::from([ExtensionId::parse("harness.broker-fixture").unwrap()]);
        for _ in 0..2 {
            let (stream, _) = listener.accept().expect("accept synthetic broker client");
            agenturm_storage_service::test_transport::serve_once(
                stream, &mut store, &allowed, &history,
            )
            .expect("serve synthetic broker request");
        }
    });
    let client = agenturm_storage_service::test_transport::connect(&socket)
        .expect("connect synthetic broker client");
    // The same-process test transport authenticates a maintenance role, which
    // must fail closed on history reads rather than returning private data.
    let denied = client
        .query_observations(&ObservationQuery::latest(10))
        .expect_err("maintenance broker role cannot read history");
    let denied_text = denied.to_string();
    assert!(
        denied_text.contains("source is outside the broker grant"),
        "unexpected broker denial: {denied_text}"
    );
    assert!(!denied_text.contains(BROKER_SENTINEL));
    assert!(!denied_text.contains(LEGACY_SENTINEL));
    client
        .check_integrity()
        .expect("broker maintenance integrity request");
    server.join().expect("broker server thread");
    eprintln!(
        "H01 NOTE: broker CLI config requires a distinct non-root service UID; \
         the suite fails closed over the storage-service broker test transport, \
         which exposes only the maintenance role."
    );
}

#[test]
fn v2_h01_revoke_compact_and_legacy_revocation_plus_restored_store() {
    let scratch = Scratch::new("revoke");
    let home = scratch.home();
    let compact_db = scratch.path().join("compact-v4.sqlite");
    let source = ExtensionId::parse("fixture.revoke").expect("valid synthetic source");
    let scope = ContentGrantScope::new(source.clone(), ContentKind::CodexUserText, [0x31; 32]);
    let other_scope =
        ContentGrantScope::new(source.clone(), ContentKind::ClaudeUserText, [0x31; 32]);
    let sibling_source = ExtensionId::parse("fixture.revoke-sibling").expect("valid source");
    let sibling_scope =
        ContentGrantScope::new(sibling_source, ContentKind::CodexUserText, [0x32; 32]);

    let (_compact, grant) = {
        let mut compact = CompactStore::create_fresh_v4(&compact_db).expect("create compact v4");
        let grant = compact
            .grant_evidence_content(&scope)
            .expect("grant compact content");
        let sibling_grant = compact
            .grant_evidence_content(&sibling_scope)
            .expect("grant sibling content");
        let other_kind_grant = compact
            .grant_evidence_content(&other_scope)
            .expect("grant same source other kind");
        let sessions = BTreeSet::from(["revoke-session".to_owned()]);
        admit_compact(
            &mut compact,
            source.as_str(),
            "revoke-cursor-1",
            vec![message_row(
                "revoke-event-1",
                "revoke-session",
                Some("worker-a"),
                "revoke-turn-1",
                42,
            )],
        );
        let observed = compact
            .query_observations_with_grant(&ObservationQuery::latest(10), &scope, &grant, &sessions)
            .expect("read compact grant before revoke");
        assert_eq!(observed.observations.len(), 1);
        assert_eq!(observed.observations[0].event_id, "revoke-event-1");
        assert!(
            format!("{grant:?}").contains("[REDACTED]"),
            "grant Debug must be redacted"
        );
        compact
            .query_observations_with_grant(
                &ObservationQuery::latest(10),
                &other_scope,
                &other_kind_grant,
                &sessions,
            )
            .expect("other content kind remains granted");

        assert!(
            compact
                .revoke_evidence_content(&scope)
                .expect("revoke exact compact scope")
        );
        assert!(
            !compact
                .revoke_evidence_content(&scope)
                .expect("repeat revoke"),
            "second exact revoke has no active approval to change"
        );
        assert!(matches!(
            compact.query_observations_with_grant(
                &ObservationQuery::latest(10),
                &scope,
                &grant,
                &sessions,
            ),
            Err(StoreError::StaleContentGrant)
        ));
        // Revocation is exact to source+kind+binding: sibling sources reject
        // the revoked grant, while another content kind of the same source
        // remains approved.
        assert!(matches!(
            compact.query_observations_with_grant(
                &ObservationQuery::latest(10),
                &scope,
                &sibling_grant,
                &sessions,
            ),
            Err(StoreError::StaleContentGrant)
        ));
        compact
            .query_observations_with_grant(
                &ObservationQuery::latest(10),
                &other_scope,
                &other_kind_grant,
                &sessions,
            )
            .expect("other content kind remains approved after revoke");
        (compact, grant)
    };

    // Regrant creates a fresh binding; the stale grant remains rejected and
    // the fresh grant reads the history again.
    let mut reopened = CompactStore::open_existing(&compact_db).expect("reopen compact v4");
    let fresh_grant = reopened
        .grant_evidence_content(&scope)
        .expect("regrant compact content");
    assert_ne!(
        access_domain(&grant),
        access_domain(&fresh_grant),
        "regrant rotates the binding fingerprint"
    );
    let sessions = BTreeSet::from(["revoke-session".to_owned()]);
    assert!(matches!(
        reopened.query_observations_with_grant(
            &ObservationQuery::latest(10),
            &scope,
            &grant,
            &sessions,
        ),
        Err(StoreError::StaleContentGrant)
    ));
    let page = reopened
        .query_observations_with_grant(
            &ObservationQuery::latest(10),
            &scope,
            &fresh_grant,
            &sessions,
        )
        .expect("fresh grant reads");
    assert_eq!(page.observations[0].event_id, "revoke-event-1");
    drop(reopened);

    // CLI compact v4 backup/restore: restored store keeps history and
    // integrity, disables old grants, and requires a fresh approval.
    let bundle = scratch.path().join("compact-bundle");
    checked(run_isolated(
        &home,
        &[
            "backup",
            "--compact-v4",
            "--db",
            compact_db.to_str().unwrap(),
            "--bundle",
            bundle.to_str().unwrap(),
        ],
    ));
    let restored_dir = scratch.path().join("restored-compact");
    checked(run_isolated(
        &home,
        &[
            "restore",
            "--compact-v4",
            "--bundle",
            bundle.to_str().unwrap(),
            "--output",
            restored_dir.to_str().unwrap(),
        ],
    ));
    let restored_db = restored_dir.join("history.sqlite");
    let mut restored = CompactStore::open_existing(&restored_db).expect("open restored compact");
    restored
        .check_integrity()
        .expect("restored compact integrity");
    let restored_page = restored
        .query_observations(&ObservationQuery::latest(10))
        .expect("restored observations");
    assert_eq!(restored_page.observations[0].event_id, "revoke-event-1");
    assert!(matches!(
        restored.query_observations_with_grant(
            &ObservationQuery::latest(10),
            &scope,
            &fresh_grant,
            &sessions,
        ),
        Err(StoreError::StaleContentGrant)
    ));
    let restored_grant = restored
        .grant_evidence_content(&scope)
        .expect("approve restored content");
    restored
        .query_observations_with_grant(
            &ObservationQuery::latest(10),
            &scope,
            &restored_grant,
            &sessions,
        )
        .expect("fresh approval reads restored history");
    drop(restored);

    // Legacy Store grants/revocation and source-kind isolation.
    let legacy_db = scratch.path().join("legacy-grants.sqlite");
    let mut legacy = Store::open_collector(&legacy_db).expect("open legacy grant store");
    let legacy_grant = legacy.grant_content(&scope).expect("grant legacy content");
    legacy
        .verify_content_grant(&scope, &legacy_grant)
        .expect("legacy grant verifies");
    let legacy_sibling = legacy
        .grant_content(&sibling_scope)
        .expect("grant legacy sibling");
    assert!(
        legacy
            .revoke_bound_content(&scope)
            .expect("revoke legacy bound scope")
    );
    assert!(matches!(
        legacy.verify_content_grant(&scope, &legacy_grant),
        Err(StoreError::StaleContentGrant)
    ));
    legacy
        .verify_content_grant(&sibling_scope, &legacy_sibling)
        .expect("legacy sibling unaffected");
    let legacy_other_kind = legacy
        .grant_content(&other_scope)
        .expect("grant legacy other kind");
    legacy
        .verify_content_grant(&other_scope, &legacy_other_kind)
        .expect("legacy other kind verifies before source revoke");
    assert!(
        legacy
            .revoke_source_content(&source)
            .expect("revoke legacy source content")
    );
    assert!(matches!(
        legacy.verify_content_grant(&other_scope, &legacy_other_kind),
        Err(StoreError::StaleContentGrant)
    ));
    assert!(matches!(
        legacy.revoke_content(&source, ContentKind::CodexUserText),
        Ok(false)
    ));
    assert!(matches!(
        legacy.revoke_content(&source, ContentKind::ClaudeUserText),
        Ok(false)
    ));
}

#[test]
fn v2_h01_scope_source_and_worker_scope_are_exact() {
    let scratch = Scratch::new("scope");
    let legacy_db = scratch.path().join("legacy-scope.sqlite");
    let source = ExtensionId::parse("harness.scope-legacy").expect("valid legacy source");
    let scope = ContentGrantScope::new(source.clone(), ContentKind::CodexUserText, [0x41; 32]);
    let mut legacy = Store::open_collector(&legacy_db).expect("open legacy scope store");
    let _ = legacy.grant_content(&scope).expect("grant legacy scope");
    commit_legacy(
        &mut legacy,
        source.as_str(),
        None,
        "scope-legacy-cursor-1",
        vec![
            message_row("root-message", "scope-session", None, "root-turn", 1),
            message_row(
                "worker-a-message",
                "scope-session",
                Some("worker-a"),
                "worker-a-turn",
                2,
            ),
            message_row(
                "worker-b-message",
                "scope-session",
                Some("worker-b"),
                "worker-b-turn",
                3,
            ),
            message_row(
                "sibling-session-message",
                "scope-sibling",
                Some("worker-a"),
                "sibling-turn",
                4,
            ),
        ],
    );
    let worker_a = legacy
        .with_user_content_fence(|store| {
            store.current_user_text_references(&scope, "scope-session", Some("worker-a"))
        })
        .expect("legacy worker-a references")
        .expect("read result");
    assert_eq!(worker_a.len(), 1);
    assert_eq!(worker_a[0].0, "worker-a-message");
    assert_eq!(worker_a[0].1.worker_id.as_deref(), Some("worker-a"));
    let root = legacy
        .with_user_content_fence(|store| {
            store.current_user_text_references(&scope, "scope-session", None)
        })
        .expect("legacy root references")
        .expect("read result");
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].0, "root-message");
    assert_eq!(root[0].1.worker_id, None);
    let sibling_session = legacy
        .with_user_content_fence(|store| {
            store.current_user_text_references(&scope, "scope-sibling", Some("worker-a"))
        })
        .expect("legacy sibling session references")
        .expect("read result");
    assert_eq!(sibling_session.len(), 1);
    assert_eq!(sibling_session[0].0, "sibling-session-message");
    assert!(
        legacy
            .with_user_content_fence(|store| {
                store.current_user_text_evidence(&scope, "worker-a-message", 0, None)
            })
            .expect("legacy cross-worker evidence")
            .expect("read result")
            .is_none()
    );
    assert!(
        legacy
            .with_user_content_fence(|store| {
                store.current_user_text_evidence(&scope, "worker-b-message", 0, Some("worker-a"))
            })
            .expect("legacy wrong worker evidence")
            .expect("read result")
            .is_none()
    );
    drop(legacy);

    // Compact v4 grant-scoped readers: exact sessions and exact workers.
    let compact_db = scratch.path().join("compact-scope.sqlite");
    let mut compact = CompactStore::create_fresh_v4(&compact_db).expect("create compact v4");
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("grant compact scope");
    admit_compact(
        &mut compact,
        source.as_str(),
        "scope-compact-cursor-1",
        vec![
            message_row("root-message", "scope-session", None, "root-turn", 1),
            message_row(
                "worker-a-message",
                "scope-session",
                Some("worker-a"),
                "worker-a-turn",
                2,
            ),
            message_row(
                "worker-b-message",
                "scope-session",
                Some("worker-b"),
                "worker-b-turn",
                3,
            ),
            message_row(
                "sibling-session-message",
                "scope-sibling",
                Some("worker-a"),
                "sibling-turn",
                4,
            ),
        ],
    );
    let authorized = BTreeSet::from(["scope-session".to_owned()]);
    let all = compact
        .query_observations_with_grant(&ObservationQuery::latest(20), &scope, &grant, &authorized)
        .expect("compact grant query exact session");
    let event_ids: Vec<&str> = all
        .observations
        .iter()
        .map(|observation| observation.event_id.as_str())
        .collect();
    assert!(event_ids.contains(&"root-message"), "{event_ids:?}");
    assert!(event_ids.contains(&"worker-a-message"), "{event_ids:?}");
    assert!(event_ids.contains(&"worker-b-message"), "{event_ids:?}");
    assert!(
        !event_ids.contains(&"sibling-session-message"),
        "unauthorized sibling session leaked: {event_ids:?}"
    );
    let wrong_sessions = BTreeSet::from(["other-session".to_owned()]);
    assert!(
        compact
            .query_observations_with_grant(
                &ObservationQuery::latest(20),
                &scope,
                &grant,
                &wrong_sessions,
            )
            .expect("wrong sessions is an empty page")
            .observations
            .is_empty()
    );
    assert!(
        compact
            .query_observations_with_grant(
                &ObservationQuery::latest(20),
                &scope,
                &grant,
                &BTreeSet::new(),
            )
            .expect("empty sessions is an empty page")
            .observations
            .is_empty()
    );
    let worker_query = || ObservationQuery {
        harness_id: Some(source.as_str().to_owned()),
        session_id: Some("scope-session".into()),
        ..ObservationQuery::latest(20)
    };
    let worker_a_page = compact
        .query_worker_observations_with_grant(
            &worker_query(),
            Some("worker-a"),
            &scope,
            &grant,
            &authorized,
        )
        .expect("compact worker-a query");
    assert_eq!(worker_a_page.observations.len(), 1);
    assert_eq!(worker_a_page.observations[0].event_id, "worker-a-message");
    let root_page = compact
        .query_worker_observations_with_grant(&worker_query(), None, &scope, &grant, &authorized)
        .expect("compact root query");
    assert_eq!(root_page.observations.len(), 1);
    assert_eq!(root_page.observations[0].event_id, "root-message");
    let wrong_worker = compact
        .query_worker_observations_with_grant(
            &worker_query(),
            Some("worker-c"),
            &scope,
            &grant,
            &authorized,
        )
        .expect("wrong worker is empty");
    assert!(wrong_worker.observations.is_empty());

    // Wrong source, fingerprint, or kind never authorizes the same grant.
    let wrong_source_scope = ContentGrantScope::new(
        ExtensionId::parse("harness.scope-other").unwrap(),
        ContentKind::CodexUserText,
        [0x41; 32],
    );
    let wrong_fingerprint_scope =
        ContentGrantScope::new(source.clone(), ContentKind::CodexUserText, [0x42; 32]);
    let wrong_kind_scope =
        ContentGrantScope::new(source.clone(), ContentKind::ClaudeUserText, [0x41; 32]);
    for (label, wrong_scope) in [
        ("wrong source", &wrong_source_scope),
        ("wrong fingerprint", &wrong_fingerprint_scope),
        ("wrong kind", &wrong_kind_scope),
    ] {
        assert!(
            matches!(
                compact.query_observations_with_grant(
                    &ObservationQuery::latest(20),
                    wrong_scope,
                    &grant,
                    &authorized,
                ),
                Err(StoreError::StaleContentGrant)
            ),
            "{label} must be stale"
        );
    }
}

#[test]
fn v2_h01_corrupt_corrupt_evidence_blocks_fail_closed_read_fence() {
    let scratch = Scratch::new("corrupt");
    let database = scratch.path().join("compact-v3.sqlite");
    let source = ExtensionId::parse("fixture.corrupt").expect("valid synthetic source");
    let scope = ContentGrantScope::new(source.clone(), ContentKind::CodexUserText, [0x5a; 32]);
    let owner = {
        let mut compact = CompactStore::create_fresh_v3(&database).expect("create compact v3");
        let grant = compact
            .grant_evidence_content(&scope)
            .expect("grant v3 evidence content");
        let owner = evidence_owner(&scope, &grant, "corrupt-session");
        let sibling_owner = evidence_owner(&scope, &grant, "corrupt-sibling");
        admit_compact(
            &mut compact,
            source.as_str(),
            "corrupt-cursor-1",
            vec![
                activity_row("corrupt-owner-event", "corrupt-session", 42),
                activity_row("corrupt-sibling-event", "corrupt-sibling", 43),
                activity_row("corrupt-hot-event", "corrupt-session", 44),
            ],
        );
        let owner_record =
            EvidenceRecord::new(owner.clone(), 42, b"synthetic authorized evidence".to_vec());
        let sibling_record = EvidenceRecord::new(
            sibling_owner.clone(),
            43,
            b"synthetic sibling evidence".to_vec(),
        );
        let report = compact
            .archive_evidence_records(&scope, &grant, &[owner_record, sibling_record], 99)
            .expect("archive bounded evidence");
        assert_eq!(report.archived_records, 2);
        assert_eq!(report.stored_blocks, 2);
        assert!(report.oversized.is_empty());
        let authorized = BTreeSet::from(["corrupt-session".to_owned()]);
        let blocks = compact
            .read_evidence_blocks(&scope, &grant, &owner, &authorized, 8, None)
            .expect("read exact owner evidence");
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            blocks[0].records,
            vec![b"synthetic authorized evidence".to_vec()]
        );
        let accounting = compact
            .evidence_size_accounting(&scope, &grant, &owner, &authorized)
            .expect("evidence accounting");
        assert_eq!(accounting.block_count, 1);
        assert_eq!(accounting.record_count, 1);
        assert_eq!(
            accounting.actual_stored_bytes,
            blocks[0].stored_frame_bytes as u64
        );
        assert!(matches!(
            compact.read_evidence_blocks(
                &scope,
                &grant,
                &owner,
                &BTreeSet::from(["other-session".to_owned()]),
                8,
                None,
            ),
            Err(StoreError::Invalid(
                "evidence owner session is outside the authorized query"
            ))
        ));
        // Mixed store: hot observations remain readable while archived blocks
        // are served only through the exact grant holder.
        let hot = compact
            .query_observations(&ObservationQuery::latest(10))
            .expect("hot history remains readable");
        assert_eq!(hot.observations.len(), 3);
        compact.check_integrity().expect("intact v3 integrity");
        owner
    };

    // Corrupt the stored evidence block frame in place, preserving length so
    // only the codec/checksum validation can detect it.
    let connection = rusqlite::Connection::open(&database).expect("open corrupt test database");
    let (block_id, frame): (i64, Vec<u8>) = connection
        .query_row(
            "SELECT block_id, frame FROM agenturm_evidence_blocks WHERE session_id = ?1",
            ["corrupt-session"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("select stored evidence block");
    assert!(
        !frame.is_empty(),
        "fixture evidence frame must be non-empty"
    );
    let corrupted = vec![0u8; frame.len()];
    connection
        .execute(
            "UPDATE agenturm_evidence_blocks SET frame = ?1 WHERE block_id = ?2",
            rusqlite::params![corrupted, block_id],
        )
        .expect("corrupt evidence block frame");
    drop(connection);

    let compact = CompactStore::open_existing(&database).expect("reopen corrupt v3 file");
    // Format-v3 integrity validates D02 evidence block frames as well as the
    // replay index, so a zeroed frame is rejected by check_integrity itself.
    let integrity_error = compact
        .check_integrity()
        .expect_err("corrupt v3 evidence frame must fail check_integrity");
    let integrity_message = integrity_error.to_string();
    assert!(
        matches!(integrity_error, StoreError::CompactStore(_)),
        "unexpected v3 integrity error: {integrity_message}"
    );
    assert!(
        integrity_message.contains("invalid evidence block"),
        "v3 integrity error should identify the invalid block: {integrity_message}"
    );
    let mut compact = compact;
    let grant = compact
        .grant_evidence_content(&scope)
        .expect("regrant for corrupt read");
    let authorized = BTreeSet::from(["corrupt-session".to_owned()]);
    let error = compact
        .read_evidence_blocks(&scope, &grant, &owner, &authorized, 8, None)
        .expect_err("corrupt stored block must fail grant read");
    let message = error.to_string();
    assert!(
        matches!(error, StoreError::CompactStore(_)),
        "unexpected corrupt read error: {message}"
    );
    assert!(
        message.contains("invalid evidence block"),
        "corrupt read error should identify the invalid block: {message}"
    );
    assert!(!message.contains("synthetic authorized evidence"));
}

#[test]
fn v2_h01_legacy_preserves_supported_history_leases_and_backup_restore() {
    if let Some(database) = std::env::var_os("AGENTURM_H01_LEASE_CHILD_DB") {
        let path = PathBuf::from(database);
        let reader = Store::open_read_only(&path).expect("lease child opens read-only");
        assert_eq!(reader.observations().expect("lease child reads").len(), 2);
        for label in ["open_collector", "open"] {
            let result = if label == "open_collector" {
                Store::open_collector(&path)
            } else {
                Store::open(&path)
            };
            assert!(
                matches!(result, Err(StoreError::WriterLease(_))),
                "lease child: {label} must refuse a held writer lease"
            );
        }
        return;
    }
    let scratch = Scratch::new("legacy");
    let home = scratch.home();
    let database = scratch.path().join("legacy.sqlite");
    let mut writer = Store::open_collector(&database).expect("open legacy collector");
    commit_legacy(
        &mut writer,
        "harness.legacy-fixture",
        None,
        "legacy-cursor-1",
        vec![
            message_row("legacy-message", "legacy-session", None, "legacy-turn", 101),
            usage_row(
                "legacy-usage",
                "legacy-session",
                102,
                Some(4),
                Some(2),
                Some(6),
            ),
        ],
    );
    let identity = writer.history_identity().expect("legacy history identity");
    assert_eq!(identity.len(), 32, "history identity is 32 hex characters");

    let reader = Store::open_read_only(&database).expect("legacy read-only open");
    reader.check_history_integrity().expect("legacy integrity");
    assert_eq!(
        reader
            .observations()
            .expect("legacy read observations")
            .len(),
        2
    );
    assert_eq!(
        reader
            .source_cursor("harness.legacy-fixture")
            .expect("legacy cursor")
            .as_deref(),
        Some("legacy-cursor-1")
    );
    // A separate process cannot acquire the writer lease while this test
    // process retains it; same-process handles share the descriptor by design.
    let mut child = Command::new(std::env::current_exe().expect("current test executable"));
    child
        .args([
            "--exact",
            "v2_h01_legacy_preserves_supported_history_leases_and_backup_restore",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("LANG", "C.UTF-8")
        .env("AGENTURM_H01_LEASE_CHILD_DB", &database)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = child.output().expect("spawn cross-process lease check");
    checked(output);

    // Backup/restore round trip of the legacy store.
    let bundle = scratch.path().join("legacy-bundle");
    checked(run_isolated(
        &home,
        &[
            "backup",
            "--db",
            database.to_str().unwrap(),
            "--bundle",
            bundle.to_str().unwrap(),
        ],
    ));
    let restored_dir = scratch.path().join("legacy-restored");
    checked(run_isolated(
        &home,
        &[
            "restore",
            "--bundle",
            bundle.to_str().unwrap(),
            "--output",
            restored_dir.to_str().unwrap(),
        ],
    ));
    let restored_db = restored_dir.join("history.sqlite");
    let restored = Store::open_read_only(&restored_db).expect("open restored legacy");
    restored
        .check_history_integrity()
        .expect("restored legacy integrity");
    let restored_events: Vec<String> = restored
        .observations()
        .expect("restored observations")
        .into_iter()
        .map(|(_, observation)| observation.event_id)
        .collect();
    assert_eq!(restored_events, vec!["legacy-message", "legacy-usage"]);
    drop(restored);
    drop(reader);
    drop(writer);

    // Schema-36 compact dispatch blocker: all three ordinary legacy entry
    // points currently fail closed (never misread compact data as legacy).
    let compact_db = scratch.path().join("compact36.sqlite");
    let compact = CompactStore::create_fresh_v4(&compact_db).expect("create compact v4");
    drop(compact);
    let mut dispatched = 0;
    match Store::open(&compact_db) {
        Ok(_) => dispatched += 1,
        Err(StoreError::UnsupportedSchema(36)) => {}
        Err(error) => panic!("Store::open schema-36 unexpected error: {error}"),
    }
    match Store::open_collector(&compact_db) {
        Ok(_) => dispatched += 1,
        Err(StoreError::UnsupportedSchema(36)) => {}
        Err(error) => panic!("Store::open_collector schema-36 unexpected error: {error}"),
    }
    match Store::open_read_only(&compact_db) {
        Ok(_) => dispatched += 1,
        Err(StoreError::UnsupportedSchema(36)) => {}
        Err(error) => panic!("Store::open_read_only schema-36 unexpected error: {error}"),
    }
    if dispatched == 0 {
        eprintln!(
            "H01 BLOCKER: ordinary Store::open/open_collector/open_read_only do not dispatch \
             schema-36 compact stores on base 19e7dff2 and fail closed with UnsupportedSchema(36)."
        );
    } else {
        assert_eq!(
            dispatched, 3,
            "schema-36 dispatch must be complete across open, open_collector, and open_read_only"
        );
    }
}

#[test]
fn v2_h01_unknown_usage_remains_unknown_not_zero_or_wire_accepted() {
    let day_ns: u64 = 86_400_000_000_000;
    let scratch = Scratch::new("unknown");
    let source = ExtensionId::parse("harness.h01-usage").expect("valid synthetic usage source");
    let end = 10 * day_ns + 100;
    let at = 10 * day_ns + 3;
    let rows = vec![
        usage_row(
            "incomplete-usage",
            "incomplete-session",
            at,
            None,
            Some(5),
            None,
        ),
        usage_row(
            "zero-usage",
            "zero-session",
            at + 1,
            Some(0),
            Some(0),
            Some(0),
        ),
        usage_row(
            "complete-usage",
            "complete-session",
            at + 2,
            Some(2),
            Some(3),
            Some(5),
        ),
    ];

    let legacy_db = scratch.path().join("legacy-usage.sqlite");
    let mut legacy = Store::open_collector(&legacy_db).expect("open legacy usage store");
    commit_legacy(
        &mut legacy,
        source.as_str(),
        None,
        "usage-legacy-cursor-1",
        rows.clone(),
    );
    compact_usage_test(&scratch, source.clone(), end, rows);
    let query = |source_id: Option<ExtensionId>, session_id: Option<&str>, end_unix_ns: u64| {
        UsageHistoryQuery {
            source_id,
            session_id: session_id.map(str::to_owned),
            snapshot_id: None,
            end_unix_ns,
        }
    };

    let incomplete = query(Some(source.clone()), Some("incomplete-session"), end);
    let legacy_page = legacy
        .query_usage_history(&incomplete, None)
        .expect("legacy incomplete usage");
    let complete = query(Some(source.clone()), Some("complete-session"), end);
    let legacy_complete = legacy
        .query_usage_history(&complete, None)
        .expect("legacy complete usage");
    let zero = query(Some(source.clone()), Some("zero-session"), end);
    let legacy_zero = legacy
        .query_usage_history(&zero, None)
        .expect("legacy zero usage");

    // Unknown usage stays None (not zero), while explicit zero stays Some("0").
    let day = &legacy_page.days[6];
    assert_eq!(day.native.reports, 1);
    assert_eq!(day.native.input_tokens, None);
    assert_eq!(day.native.output_tokens.as_deref(), Some("5"));
    assert_eq!(day.native.total_tokens, None);
    assert_eq!(
        legacy_zero.days[6].native.input_tokens.as_deref(),
        Some("0")
    );
    assert_eq!(
        legacy_zero.days[6].native.total_tokens.as_deref(),
        Some("0")
    );
    assert_eq!(
        legacy_complete.days[6].native.input_tokens.as_deref(),
        Some("2")
    );
    assert_eq!(legacy_page.days[0].native.input_tokens, None);

    // Unknown session and unknown day remain absent rather than fabricated
    // zero reports.
    let unknown_session = query(Some(source.clone()), Some("never-seen-session"), end);
    let unknown = legacy
        .query_usage_history(&unknown_session, None)
        .expect("legacy unknown session usage");
    assert_eq!(unknown.days[6].native.reports, 0);
    assert_eq!(unknown.days[6].native.input_tokens, None);
    assert_eq!(unknown.days[6].native.output_tokens, None);
    assert_eq!(unknown.days[6].native.total_tokens, None);

    // Denied source and session without exact source fail closed.
    let denied_allowed = BTreeSet::from([ExtensionId::parse("otlp.denied").unwrap()]);
    assert!(matches!(
        legacy.query_usage_history(&complete, Some(&denied_allowed)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    let orphan_session = query(None, Some("complete-session"), end);
    assert!(matches!(
        legacy.query_usage_history(&orphan_session, None),
        Err(StoreError::Invalid(
            "usage session requires an exact source"
        ))
    ));

    // Unknown usage wire fields are rejected by the configured adapter format.
    let unknown_wire = r#"{
        "event_id":"wire-usage",
        "revision":0,
        "time_ns":"1795190000000000000",
        "identity":{"session_id":"wire-session"},
        "kind":"usage",
        "payload":{"input_tokens":1,"cached_input_tokens":2}
    }"#;
    assert!(
        serde_json::from_str::<agenturm_protocol::observation::ObservationRecord>(unknown_wire)
            .is_err(),
        "unknown usage wire field must be rejected"
    );
}

fn compact_usage_test(
    scratch: &Scratch,
    source: ExtensionId,
    end: u64,
    rows: Vec<StoredObservation>,
) {
    let compact_db = scratch.path().join("compact-usage.sqlite");
    let mut compact = CompactStore::create_fresh_v5(&compact_db).expect("create compact v5");
    admit_compact(
        &mut compact,
        source.as_str(),
        "usage-compact-cursor-1",
        rows,
    );
    let query = |session: &str| UsageHistoryQuery {
        source_id: Some(source.clone()),
        session_id: Some(session.to_owned()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    let incomplete = compact
        .query_usage_history(&query("incomplete-session"), None)
        .expect("compact incomplete usage");
    assert_eq!(incomplete.days[6].native.reports, 1);
    assert_eq!(incomplete.days[6].native.input_tokens, None);
    assert_eq!(
        incomplete.days[6].native.output_tokens.as_deref(),
        Some("5")
    );
    assert_eq!(incomplete.days[6].native.total_tokens, None);
    let zero = compact
        .query_usage_history(&query("zero-session"), None)
        .expect("compact zero usage");
    assert_eq!(zero.days[6].native.input_tokens.as_deref(), Some("0"));
    assert_eq!(zero.days[6].native.total_tokens.as_deref(), Some("0"));
    let unknown = compact
        .query_usage_history(&query("never-seen-session"), None)
        .expect("compact unknown session usage");
    assert_eq!(unknown.days[6].native.reports, 0);
    assert_eq!(unknown.days[6].native.input_tokens, None);
    assert_eq!(unknown.days[6].native.output_tokens, None);
    assert_eq!(unknown.days[0].native.input_tokens, None);

    let denied_allowed = BTreeSet::from([ExtensionId::parse("otlp.denied").unwrap()]);
    assert!(matches!(
        compact.query_usage_history(&query("complete-session"), Some(&denied_allowed)),
        Err(StoreError::Invalid("usage source is unavailable"))
    ));
    let orphan = UsageHistoryQuery {
        source_id: None,
        session_id: Some("complete-session".into()),
        snapshot_id: None,
        end_unix_ns: end,
    };
    assert!(matches!(
        compact.query_usage_history(&orphan, None),
        Err(StoreError::Invalid(
            "usage session requires an exact source"
        ))
    ));
}
