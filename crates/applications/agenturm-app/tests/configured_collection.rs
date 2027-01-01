use agenturm_app::{AgenturmApp, execute_inspect};
use agenturm_kernel::ObservationQuery;
use agenturm_lifecycle_extension_fixture::LifecycleExtensionPlugin;
use agenturm_store::Store;
use agenturm_ui::UiModel;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use sha2::{Digest, Sha256};

#[cfg(target_os = "linux")]
#[path = "support/cockpit_pty.rs"]
mod cockpit_pty;

#[cfg(target_os = "linux")]
#[path = "configured_collection/cockpit.rs"]
mod configured_cockpit;

#[cfg(unix)]
#[path = "fixtures/crash_recovery.rs"]
mod crash_recovery;

fn temporary_directory() -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "agenturm-app-collect-e2e-{}-{nonce}",
        std::process::id()
    ))
}

#[cfg(unix)]
fn write_discovery_fixture(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("fixture path has parent"))
        .expect("create discovery fixture directory");
    fs::write(path, content).expect("write discovery fixture");
}

#[cfg(unix)]
fn packaged_discovery_descriptor(name: &str) -> serde_json::Value {
    match name {
        "codex" => serde_json::json!({
            "namespace": "codex",
            "root_env": "CODEX_HOME",
            "default_root": ".codex/sessions",
            "env_suffix": "sessions",
            "shape": "codex_jsonl_tree"
        }),
        "pi" => serde_json::json!({
            "namespace": "pi",
            "root_env": "PI_CODING_AGENT_DIR",
            "default_root": ".pi/agent/sessions",
            "env_suffix": "sessions",
            "shape": "jsonl_tree"
        }),
        "claude" => serde_json::json!({
            "namespace": "claude",
            "root_env": "CLAUDE_CONFIG_DIR",
            "default_root": ".claude/projects",
            "env_suffix": "projects",
            "shape": "jsonl_tree"
        }),
        "kiro" => serde_json::json!({
            "namespace": "kiro",
            "root_env": "KIRO_HOME",
            "default_root": ".kiro/sessions",
            "env_suffix": "sessions",
            "shape": "kiro_jsonl_tree"
        }),
        "opencode" => serde_json::json!({
            "namespace": "opencode",
            "root_env": "OPENCODE_DB",
            "default_root": ".local/share/opencode/opencode.db",
            "macos_default_root": "Library/Application Support/opencode/opencode.db",
            "fallback_base_env": "XDG_DATA_HOME",
            "fallback_suffix": "opencode/opencode.db",
            "shape": "sqlite_file"
        }),
        _ => unreachable!("unknown packaged discovery provider"),
    }
}

#[cfg(unix)]
fn discovery_bundle(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let bundle = root.join("bundle");
    let bin = bundle.join("bin");
    fs::create_dir_all(&bin).expect("create bundle bin directory");
    let app = bin.join("agenturm");
    fs::copy(env!("CARGO_BIN_EXE_agenturm"), &app)
        .expect("copy agenturm binary into fixture bundle");
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755))
        .expect("make fixture bundle binary executable");
    fs::write(
        bin.join("agenturm-plugin-host"),
        b"synthetic plugin host placeholder",
    )
    .expect("write synthetic plugin host placeholder");
    let plugins = ["codex", "pi", "claude", "kiro", "opencode"]
        .into_iter()
        .map(|name| {
            let relative = format!("bin/agenturm-{name}-harness");
            let adapter = bundle.join(&relative);
            fs::write(&adapter, format!("synthetic {name} adapter"))
                .expect("write synthetic adapter");
            let digest = format!("{:x}", Sha256::digest(fs::read(&adapter).unwrap()));
            serde_json::json!({
                "plugin_id": format!("example.rust-{name}-harness"),
                "adapter": relative,
                "sha256": digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
                "discovery": packaged_discovery_descriptor(name),
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        bundle.join("agenturm-plugins.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "plugins": plugins,
        }))
        .unwrap(),
    )
    .expect("write synthetic plugin catalog");
    let home = root.join("home");
    fs::create_dir_all(&home).expect("create disposable home");
    let state = root.join("state");
    fs::create_dir_all(&state).expect("create disposable state directory");
    (app, home, state)
}

#[cfg(unix)]
fn run_discover(
    app: &Path,
    home: &Path,
    arguments: &[&str],
    environment: &[(&str, &str)],
) -> std::process::Output {
    let mut command = Command::new(app);
    command
        .args(arguments)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "");
    for (name, value) in environment {
        command.env(name, value);
    }
    command.output().expect("run fixture bundle discovery")
}

#[cfg(unix)]
fn parsed_discovery(output: &std::process::Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "discovery failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("discovery output is JSON")
}

#[cfg(unix)]
fn discovery_sources_by_plugin(config: &serde_json::Value) -> BTreeMap<String, Vec<PathBuf>> {
    let mut sources = BTreeMap::<String, Vec<PathBuf>>::new();
    for source in config["sources"]
        .as_array()
        .expect("discovery config contains sources")
    {
        sources
            .entry(source["plugin_id"].as_str().unwrap().to_owned())
            .or_default()
            .push(PathBuf::from(source["source_root"].as_str().unwrap()));
    }
    sources
}

#[cfg(unix)]
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonicalize existing discovery fixture")
}

#[cfg(unix)]
#[test]
fn discover_cli_resolves_platform_defaults_overrides_and_stable_source_ids() {
    let root = temporary_directory();
    let (app, home, _) = discovery_bundle(&root);
    let codex = home.join(".codex/sessions/2026/11/20/session.jsonl");
    let pi = home.join(".pi/agent/sessions/project/session.jsonl");
    let claude = home.join(".claude/projects/example/session.jsonl");
    let kiro = home.join(".kiro/sessions/example/sess_fixture/messages.jsonl");
    let opencode_linux = home.join(".local/share/opencode/opencode.db");
    let opencode_macos = home.join("Library/Application Support/opencode/opencode.db");
    write_discovery_fixture(
        &codex,
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"fixture\"}}\n",
    );
    write_discovery_fixture(&pi, "{\"type\":\"session\",\"id\":\"fixture\"}\n");
    write_discovery_fixture(&claude, "{\"type\":\"user\",\"sessionId\":\"fixture\"}\n");
    write_discovery_fixture(&kiro, "{\"id\":\"fixture\"}\n");
    write_discovery_fixture(&opencode_linux, "synthetic sqlite fixture\n");
    write_discovery_fixture(&opencode_macos, "synthetic macos sqlite fixture\n");
    let unrelated = home.join("Library/Application Support/Unrelated/secret.jsonl");
    write_discovery_fixture(&unrelated, "{}\n");

    let first_output = run_discover(
        &app,
        &home,
        &["discover", "--sessions-per-harness", "8"],
        &[],
    );
    let first = parsed_discovery(&first_output);
    assert_eq!(first["version"], 2);
    assert!(first.get("follow").is_none());
    let default_expected = [
        ("example.rust-claude-harness", canonical(&claude)),
        ("example.rust-codex-harness", canonical(&codex)),
        ("example.rust-kiro-harness", canonical(&kiro)),
        (
            "example.rust-opencode-harness",
            canonical(if cfg!(target_os = "macos") {
                &opencode_macos
            } else {
                &opencode_linux
            }),
        ),
        ("example.rust-pi-harness", canonical(&pi)),
    ];
    let default_sources = discovery_sources_by_plugin(&first);
    assert_eq!(default_sources.len(), 5, "{first}");
    for (plugin, expected) in &default_expected {
        assert_eq!(
            default_sources.get(*plugin),
            Some(&vec![expected.clone()]),
            "{plugin}: {first}"
        );
    }
    let source_ids = first["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["source_id"].as_str().unwrap().to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(source_ids.len(), 5);
    let second = parsed_discovery(&run_discover(
        &app,
        &home,
        &["discover", "--sessions-per-harness", "8"],
        &[],
    ));
    assert_eq!(first, second, "source IDs and ordering must be stable");

    let follow_output = run_discover(
        &app,
        &home,
        &["discover", "--follow", "--sessions-per-harness", "8"],
        &[],
    );
    let follow = parsed_discovery(&follow_output);
    assert_eq!(follow["follow"]["sessions_per_harness"], 8);
    let targets = follow["follow"]["targets"]
        .as_array()
        .expect("follow config contains targets");
    assert_eq!(targets.len(), 5);
    let default_follow_expected = [
        (
            "example.rust-claude-harness",
            canonical(&home.join(".claude/projects")),
        ),
        (
            "example.rust-codex-harness",
            canonical(&home.join(".codex/sessions")),
        ),
        (
            "example.rust-kiro-harness",
            canonical(&home.join(".kiro/sessions")),
        ),
        (
            "example.rust-opencode-harness",
            canonical(if cfg!(target_os = "macos") {
                &opencode_macos
            } else {
                &opencode_linux
            }),
        ),
        (
            "example.rust-pi-harness",
            canonical(&home.join(".pi/agent/sessions")),
        ),
    ];
    let follow_roots = targets
        .iter()
        .map(|target| {
            (
                target["plugin_id"].as_str().unwrap().to_owned(),
                canonical(Path::new(target["root"].as_str().unwrap())),
            )
        })
        .collect::<BTreeMap<_, _>>();
    for (plugin, expected) in &default_follow_expected {
        assert_eq!(
            follow_roots.get(*plugin),
            Some(expected),
            "{plugin}: {follow}"
        );
    }
    let second_follow = parsed_discovery(&run_discover(
        &app,
        &home,
        &["discover", "--follow", "--sessions-per-harness", "8"],
        &[],
    ));
    assert_eq!(follow, second_follow, "follow targets must be stable");

    let custom = root.join("custom root ü");
    let codex_home = custom.join("codex home");
    let pi_home = custom.join("pi home");
    let claude_home = custom.join("claude home");
    let kiro_home = custom.join("kiro home");
    let opencode_db = custom.join("opencode data/opencode.db");
    let override_files = [
        (
            "example.rust-claude-harness",
            claude_home.join("projects/override.jsonl"),
            "CLAUDE_CONFIG_DIR",
            claude_home.to_str().unwrap().to_owned(),
        ),
        (
            "example.rust-codex-harness",
            codex_home.join("sessions/override.jsonl"),
            "CODEX_HOME",
            codex_home.to_str().unwrap().to_owned(),
        ),
        (
            "example.rust-kiro-harness",
            kiro_home.join("sessions/example/sess_override/messages.jsonl"),
            "KIRO_HOME",
            kiro_home.to_str().unwrap().to_owned(),
        ),
        (
            "example.rust-opencode-harness",
            opencode_db.clone(),
            "OPENCODE_DB",
            opencode_db.to_str().unwrap().to_owned(),
        ),
        (
            "example.rust-pi-harness",
            pi_home.join("sessions/override.jsonl"),
            "PI_CODING_AGENT_DIR",
            pi_home.to_str().unwrap().to_owned(),
        ),
    ];
    for (_, path, _, _) in &override_files {
        write_discovery_fixture(path, "{}\n");
    }
    let override_environment = override_files
        .iter()
        .map(|(_, _, name, value)| (*name, value.as_str()))
        .collect::<Vec<_>>();
    let overridden = parsed_discovery(&run_discover(
        &app,
        &home,
        &["discover", "--sessions-per-harness", "8"],
        &override_environment,
    ));
    let override_sources = discovery_sources_by_plugin(&overridden);
    assert_eq!(override_sources.len(), 5, "{overridden}");
    for (plugin, path, _, _) in &override_files {
        assert_eq!(
            override_sources.get(*plugin),
            Some(&vec![canonical(path)]),
            "{plugin}: {overridden}"
        );
    }
    assert!(
        override_sources
            .values()
            .flatten()
            .all(|path| *path != canonical(&codex)
                && *path != canonical(&pi)
                && *path != canonical(&claude)
                && *path != canonical(&kiro)
                && *path != canonical(&opencode_linux)
                && *path != canonical(&opencode_macos)),
        "overrides must suppress default roots: {overridden}"
    );

    let fallback_base = custom.join("xdg data");
    let fallback_opencode = fallback_base.join("opencode/opencode.db");
    write_discovery_fixture(&fallback_opencode, "synthetic xdg fixture\n");
    let fallback = parsed_discovery(&run_discover(
        &app,
        &home,
        &["discover", "--sessions-per-harness", "8"],
        &[
            ("CODEX_HOME", ""),
            ("OPENCODE_DB", ""),
            ("XDG_DATA_HOME", fallback_base.to_str().unwrap()),
        ],
    ));
    let fallback_sources = discovery_sources_by_plugin(&fallback);
    assert_eq!(
        fallback_sources["example.rust-codex-harness"],
        vec![canonical(&codex)]
    );
    assert_eq!(
        fallback_sources["example.rust-opencode-harness"],
        vec![canonical(&fallback_opencode)]
    );

    let relative = run_discover(
        &app,
        &home,
        &["discover", "--sessions-per-harness", "8"],
        &[("CODEX_HOME", "relative/codex")],
    );
    assert_eq!(relative.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&relative.stderr)
            .contains("discovery root environment variable for codex must be absolute"),
        "{}",
        String::from_utf8_lossy(&relative.stderr)
    );
    fs::remove_dir_all(root).expect("remove discovery fixture directory");
}

#[cfg(unix)]
#[test]
fn explicit_follow_config_roots_override_environment_discovery() {
    let root = temporary_directory();
    let (app, home, state) = discovery_bundle(&root);
    let bundle = root.join("bundle");
    let environment_codex = root.join("environment-codex");
    write_discovery_fixture(
        &environment_codex.join("sessions/from-environment.jsonl"),
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"environment\"}}\n",
    );
    let explicit = root.join("explicit roots");
    let mut targets = Vec::new();
    for name in ["codex", "pi", "claude", "kiro", "opencode"] {
        let target_root = explicit.join(name);
        fs::create_dir_all(&target_root).expect("create explicit discovery root");
        targets.push(serde_json::json!({
            "namespace": name,
            "plugin_id": format!("example.rust-{name}-harness"),
            "root": target_root,
            "shape": match name {
                "codex" => "codex_jsonl_tree",
                "kiro" => "kiro_jsonl_tree",
                "opencode" => "sqlite_file",
                _ => "jsonl_tree",
            },
        }));
    }
    let config_path = state.join("sources.json");
    fs::write(
        &config_path,
        serde_json::to_vec(&serde_json::json!({
            "version": 2,
            "plugin_host": bundle.join("bin/agenturm-plugin-host"),
            "plugin_catalog": bundle.join("agenturm-plugins.json"),
            "follow": {
                "targets": targets,
                "sessions_per_harness": 4
            }
        }))
        .unwrap(),
    )
    .expect("write explicit follow config");
    let database = state.join("explicit-history.sqlite");
    let output = Command::new(&app)
        .args([
            "collect",
            "--config",
            config_path.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "")
        .env("CODEX_HOME", &environment_codex)
        .output()
        .expect("run explicit follow config collection");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "explicit follow config failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("0 sources checked; 0 source failures; 0 global failures"),
        "{stdout}"
    );
    assert!(!stdout.contains("from-environment"), "{stdout}");
    fs::remove_dir_all(root).expect("remove explicit follow fixture directory");
}

#[cfg(unix)]
fn standalone_harness_paths() -> Option<(String, String)> {
    let (Ok(host), Ok(adapter)) = (
        std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var("AGENTURM_RUNTIME_STANDALONE_ADAPTER"),
    ) else {
        eprintln!("skipping standalone harness test: set plugin host and standalone adapter paths");
        return None;
    };
    Some((host, adapter))
}

#[cfg(unix)]
fn standalone_collection_config(
    root: &std::path::Path,
    host: &str,
    adapter: &str,
    observation_format: &str,
    inputs: &[(&str, &str)],
) -> PathBuf {
    const PLUGIN_ID: &str = "fixture.standalone-harness";
    fs::create_dir_all(root).expect("create standalone fixture directory");
    let hash = Command::new("sha256sum")
        .arg(adapter)
        .output()
        .expect("hash independently built adapter");
    assert!(hash.status.success());
    let sha256 = std::str::from_utf8(&hash.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let catalog = serde_json::json!({
        "version": 1,
        "plugins": [{
            "plugin_id": PLUGIN_ID,
            "adapter": adapter,
            "sha256": sha256,
            "protocol": 1,
            "features": ["source-adapter/1", "configured-root/1"],
            "observation_format": observation_format,
        }]
    });
    fs::write(
        root.join("plugins.json"),
        serde_json::to_vec(&catalog).unwrap(),
    )
    .expect("write standalone plugin catalog");
    let sources: Vec<_> = inputs
        .iter()
        .map(|(source_id, input)| {
            let source_root = root.join(source_id);
            fs::write(&source_root, input).expect("write native fixture input");
            serde_json::json!({
                "plugin_id": PLUGIN_ID,
                "source_root": source_root,
                "source_id": source_id,
            })
        })
        .collect();
    let config = serde_json::json!({
        "version": 2,
        "plugin_host": host,
        "plugin_catalog": "plugins.json",
        "sources": sources,
    });
    let path = root.join("sources.json");
    fs::write(&path, serde_json::to_vec(&config).unwrap())
        .expect("write standalone collection config");
    path
}

#[cfg(unix)]
fn collect_once(config: &std::path::Path, database: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .arg("collect")
        .arg("--config")
        .arg(config)
        .arg("--db")
        .arg(database)
        .output()
        .expect("run configured collection CLI")
}

#[cfg(unix)]
#[test]
fn standalone_harness_commits_without_admitting_malformed_or_failed_sources() {
    let Some((host, adapter)) = standalone_harness_paths() else {
        return;
    };
    let root = temporary_directory();
    let config = standalone_collection_config(
        &root,
        &host,
        &adapter,
        "agenturm-observations/1",
        &[
            ("harness.crash", "crash"),
            ("harness.malformed", "malformed"),
            ("harness.standalone", "tokens=42\n"),
        ],
    );
    let database = root.join("agenturm.sqlite");
    let output = collect_once(&config, &database);
    let summary = std::str::from_utf8(&output.stdout).expect("collection output is UTF-8");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        summary.contains("3 sources checked; 2 source failures; 0 global failures"),
        "{summary}"
    );
    assert!(
        summary.contains("harness.crash: AdmissionPoll: plugin host closed its data pipe"),
        "{summary}"
    );
    assert!(
        summary.contains(
            "harness.malformed: AdmissionPoll: source batch rejected: invalid observation schema"
        ),
        "{summary}"
    );
    assert!(
        summary.contains("harness.standalone: committed 1 observation(s)"),
        "{summary}"
    );
    assert_eq!(summary.matches("ACK sent=true").count(), 1, "{summary}");

    let snapshot = execute_inspect(&database).expect("reopen committed collection history");
    assert!(snapshot.failures.is_empty());
    assert_eq!(snapshot.observations.len(), 1);
    let observation = &snapshot.observations[0];
    assert_eq!(observation.harness_id.as_str(), "harness.standalone");
    assert_eq!(observation.event_id, "standalone-event-1");
    assert_eq!(observation.observed_at_unix_ns, 9_007_199_254_740_993);
    assert_eq!(
        observation.identity.session_id.as_deref(),
        Some("standalone-session")
    );
    assert!(matches!(
        observation.kind,
        agenturm_kernel::ObservationKind::Usage {
            input_tokens: Some(42),
            ..
        }
    ));

    let store = Store::open_read_only(&database).expect("reopen checkpoints");
    assert_eq!(
        store
            .source_cursor("harness.standalone")
            .unwrap()
            .as_deref(),
        Some("standalone-record-1")
    );
    assert_eq!(store.source_cursor("harness.crash").unwrap(), None);
    assert_eq!(store.source_cursor("harness.malformed").unwrap(), None);
    drop(store);
    fs::remove_dir_all(root).expect("remove standalone fixture directory");
}

#[cfg(target_os = "linux")]
#[test]
fn standalone_provider_failure_reaches_selected_task() {
    let Some((host, adapter)) = standalone_harness_paths() else {
        return;
    };
    let root = temporary_directory();
    let config = standalone_collection_config(
        &root,
        &host,
        &adapter,
        "agenturm-observations/1",
        &[("fixture.unrelated", "provider-failure")],
    );
    let db = root.join("history.sqlite");
    assert!(collect_once(&config, &db).status.success());
    let rows = execute_inspect(&db).unwrap().observations;
    assert!(rows.iter().any(|row|matches!(&row.kind,agenturm_kernel::ObservationKind::Lifecycle{reason_code:Some(code),..} if code=="provider_http_429_retry_ms_90000")));
    if std::env::var_os("AGENTURM_TEST_PYTHON").is_some() {
        let mut ui = cockpit_pty::Cockpit::launch_classic(
            env!("CARGO_BIN_EXE_agenturm"),
            &root,
            Some(&db),
            140,
            36,
        );
        ui.wait(
            &[
                "Provider rate limit (HTTP 429)",
                "Retry delay at failure: 1m 30s",
            ],
            &["Execution reported an error"],
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn standalone_harness_admits_observability_story_with_or_without_decision() {
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
    use agenturm_kernel::permission::{
        PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
    };
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, WorkerLaunch};

    fn event<'a>(rows: &'a [Observation], source: &str, id: &str) -> &'a Observation {
        rows.iter()
            .find(|row| row.harness_id.as_str() == source && row.event_id == id)
            .unwrap_or_else(|| panic!("missing {source}/{id}"))
    }

    let Some((host, adapter)) = standalone_harness_paths() else {
        return;
    };
    const FULL: &str = "fixture.4d9a";
    const OMITTED: &str = "fixture.391e";
    const APPROVAL_ID: &str = "63daa832c89d5e71536d940ad156333ed54a3a0ea3450d741370a36a9dead094";
    const INPUT_ID: &str = "4dbceb8ee2794b8a4af7f5907731ee9e6df7f8668c0c94775e4feda236691cbc";

    let root = temporary_directory();
    let config = standalone_collection_config(
        &root,
        &host,
        &adapter,
        "agenturm-observations/1",
        &[
            (FULL, "observability=waiting"),
            (OMITTED, "observability=waiting"),
        ],
    );
    let database = root.join("agenturm.sqlite");
    let collect = |cursor: &str, full_inserted: usize, omitted_inserted: usize| {
        let output = collect_once(&config, &database);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "collection failed: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout.matches("ACK sent=true").count(), 2, "{stdout}");
        let store = Store::open_read_only(&database).expect("reopen durable story");
        for (source, inserted) in [(FULL, full_inserted), (OMITTED, omitted_inserted)] {
            let committed = format!("{source}: committed {inserted} observation(s)");
            let replay = format!("{source}: replay confirmed (0 newly inserted)");
            assert!(
                stdout.contains(&committed) || (inserted == 0 && stdout.contains(&replay)),
                "{stdout}"
            );
            assert_eq!(
                store.source_cursor(source).unwrap().as_deref(),
                Some(cursor)
            );
        }
        store
            .query_observations(&ObservationQuery::latest(32))
            .unwrap()
            .observations
    };
    let advance = |full: &str, omitted: &str| {
        fs::write(root.join(FULL), full).expect("advance full story");
        fs::write(root.join(OMITTED), omitted).expect("advance story without decision");
    };
    let identity = |session: &str, worker: Option<&str>, turn: &str, operation: Option<&str>| {
        ObservationIdentity {
            worker_id: worker.map(str::to_owned),
            turn_id: Some(turn.into()),
            operation_id: operation.map(str::to_owned),
            ..ObservationIdentity::session(session)
        }
    };
    let request = |id: &str, kind| {
        ObservationKind::NativeRequest(NativeRequest {
            request_id: id.into(),
            request_kind: kind,
            state: NativeRequestState::Requested,
        })
    };
    let lifecycle = |state: &str| ObservationKind::Lifecycle {
        state: state.into(),
        reason_code: None,
    };
    let succeeded = |category: &str| ObservationKind::Tool {
        category: category.into(),
        result: "succeeded".into(),
        operation: None,
    };

    let waiting = collect("c-6e1b", 8, 8);
    assert_eq!(waiting.len(), 16);
    let pending = || {
        let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
            .args(["attention", "status", "--db"])
            .arg(&database)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let snapshot: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(snapshot["partial"], false);
        snapshot["pending"].as_array().unwrap().clone()
    };
    let requests = pending();
    assert_eq!(requests.len(), 4);
    for source in [FULL, OMITTED] {
        assert!(requests.iter().any(|row| row["source_id"] == source
            && row["event_id"] == "e-f7e8"
            && row["reason_code"] == "native_approval_request"));
        assert!(requests.iter().any(|row| row["source_id"] == source
            && row["event_id"] == "e-c073"
            && row["reason_code"] == "native_user_input_request"));
    }
    for source in [FULL, OMITTED] {
        let event = |id| event(&waiting, source, id);
        let approval = event("e-f7e8");
        assert_eq!(
            approval.identity,
            identity("s-f261", None, "t-532e", Some("o-e764"))
        );
        assert_eq!(
            approval.kind,
            request(APPROVAL_ID, NativeRequestKind::Approval)
        );
        let input = event("e-c073");
        assert_eq!(
            input.identity,
            identity("s-29c7", Some("w-8ed1"), "t-c4bd", Some("o-ad31"))
        );
        assert_eq!(input.kind, request(INPUT_ID, NativeRequestKind::UserInput));
        let launch = event("e-293e");
        assert_eq!(
            launch.identity,
            identity("s-29c7", None, "t-9e82", Some("o-1d93"))
        );
        assert_eq!(
            launch.kind,
            ObservationKind::WorkerLaunch(WorkerLaunch {
                child_worker_id: "w-8ed1".into()
            })
        );
        assert!(approval.observed_at_unix_ns < input.observed_at_unix_ns);

        let check = event("e-b5a8");
        assert_eq!(
            check.identity,
            identity("s-a702", None, "t-30cf", Some("o-3f9c"))
        );
        assert!(
            matches!(&check.kind, ObservationKind::Check { category, result } if category == "test" && result == "passed")
        );
        let edit = event("e-28fc");
        assert_eq!(
            edit.identity,
            identity("s-a702", None, "t-30cf", Some("o-fd4d"))
        );
        assert!(matches!(&edit.kind, ObservationKind::FileEdit(edit) if edit.updated == 1));
        let ended = event("e-89a3");
        assert_eq!(ended.identity, identity("s-a702", None, "t-30cf", None));
        assert_eq!(ended.kind, lifecycle("completed"));
        assert!(check.observed_at_unix_ns < edit.observed_at_unix_ns);
        assert!(edit.observed_at_unix_ns < ended.observed_at_unix_ns);

        let running = event("e-e421");
        assert_eq!(running.identity, identity("s-3fd8", None, "t-524c", None));
        assert_eq!(running.kind, lifecycle("running"));
        let file_tool = event("e-609f");
        assert_eq!(
            file_tool.identity,
            identity("s-3fd8", None, "t-524c", Some("o-daf4"))
        );
        assert_eq!(file_tool.kind, succeeded("file"));
        assert!(running.observed_at_unix_ns < file_tool.observed_at_unix_ns);
    }

    advance(
        "observability=resumed",
        "observability=resumed-without-decision",
    );
    let resumed = collect("c-77f3", 2, 1);
    assert_eq!(resumed.len(), 19);
    let requests = pending();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .any(|row| row["source_id"] == OMITTED && row["event_id"] == "e-f7e8")
    );
    assert!(
        !requests
            .iter()
            .any(|row| row["source_id"] == FULL && row["event_id"] == "e-f7e8")
    );
    assert!(waiting.iter().all(|row| resumed.contains(row)));
    let decisions: Vec<_> = resumed
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::PermissionDecision(_)))
        .collect();
    let [decision] = decisions.as_slice() else {
        panic!("expected one observed decision")
    };
    assert_eq!(*decision, event(&resumed, FULL, "e-c458"));
    let operation = identity("s-f261", None, "t-532e", Some("o-e764"));
    let turn = identity("s-f261", None, "t-532e", None);
    assert_eq!(decision.identity, operation);
    assert_eq!(
        decision.kind,
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: Some(APPROVAL_ID.into()),
            decision: PermissionDecisionKind::Allowed,
            capability: "shell".into(),
            target: "cargo test -p billing".into(),
            scope: PermissionScope::Once,
            origin: PermissionOrigin::User,
        })
    );
    for source in [FULL, OMITTED] {
        let running = event(&resumed, source, "e-7c30");
        assert_eq!(running.identity, turn);
        assert_eq!(running.kind, lifecycle("running"));
        assert!(decision.observed_at_unix_ns < running.observed_at_unix_ns);
    }
    assert!(!resumed.iter().any(|row| row.kind == succeeded("shell")));

    advance(
        "observability=completed",
        "observability=completed-without-decision",
    );
    let completed = collect("c-139a", 2, 2);
    assert_eq!(completed.len(), 23);
    let requests = pending();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|row| row["event_id"] == "e-c073"));
    assert!(resumed.iter().all(|row| completed.contains(row)));
    for source in [FULL, OMITTED] {
        let event = |id| event(&completed, source, id);
        let outcome = event("e-d42b");
        assert_eq!(outcome.identity, operation);
        assert_eq!(outcome.kind, succeeded("shell"));
        let ended = event("e-09d8");
        assert_eq!(ended.identity, turn);
        assert_eq!(ended.kind, lifecycle("completed"));
        assert!(event("e-7c30").observed_at_unix_ns < outcome.observed_at_unix_ns);
        assert!(outcome.observed_at_unix_ns < ended.observed_at_unix_ns);
    }
    assert_eq!(collect("c-139a", 0, 0), completed);
    fs::remove_dir_all(root).expect("remove standalone story directory");
}

#[cfg(unix)]
#[test]
fn standalone_harness_replays_matched_closure_without_a_permission_decision() {
    use agenturm_kernel::ObservationKind;
    use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};

    let Some((host, adapter)) = standalone_harness_paths() else {
        return;
    };
    const SELECTED: &str = "fixture.closure";
    const CONTROL: &str = "fixture.closure-control";
    const REQUEST_EVENT: &str = "e-f7e8";
    const CLOSURE_EVENT: &str = "e-a48d";
    const REQUEST_ID: &str = "63daa832c89d5e71536d940ad156333ed54a3a0ea3450d741370a36a9dead094";

    let root = temporary_directory();
    let config = standalone_collection_config(
        &root,
        &host,
        &adapter,
        "agenturm-observations/1",
        &[
            (SELECTED, "observability=waiting"),
            (CONTROL, "observability=waiting"),
        ],
    );
    let database = root.join("agenturm.sqlite");
    let collect = |cursor: &str, selected_inserted: usize, control_inserted: usize| {
        let output = collect_once(&config, &database);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "collection failed: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(stdout.matches("ACK sent=true").count(), 2, "{stdout}");
        for (source, inserted) in [(SELECTED, selected_inserted), (CONTROL, control_inserted)] {
            let committed = format!("{source}: committed {inserted} observation(s)");
            let replay = format!("{source}: replay confirmed (0 newly inserted)");
            assert!(
                stdout.contains(&committed) || (inserted == 0 && stdout.contains(&replay)),
                "{stdout}"
            );
        }
        let store = Store::open_read_only(&database).expect("reopen durable closure history");
        assert_eq!(
            store.source_cursor(SELECTED).unwrap().as_deref(),
            Some(cursor)
        );
        assert_eq!(
            store.source_cursor(CONTROL).unwrap().as_deref(),
            Some("c-6e1b")
        );
        store
            .query_observations(&ObservationQuery::latest(32))
            .unwrap()
            .observations
    };
    let pending = || {
        let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
            .args(["attention", "status", "--db"])
            .arg(&database)
            .output()
            .expect("read attention from the durable history");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let snapshot: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(snapshot["partial"], false);
        let mut requests: Vec<_> = snapshot["pending"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["source_id"].as_str().unwrap().to_owned(),
                    row["event_id"].as_str().unwrap().to_owned(),
                    row["reason_code"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        requests.sort();
        requests
    };

    let waiting = collect("c-6e1b", 8, 8);
    assert_eq!(waiting.len(), 16);
    let mut expected_pending = pending();
    assert_eq!(expected_pending.len(), 4);
    expected_pending.retain(|(source, event, reason)| {
        !(source == SELECTED && event == REQUEST_EVENT && reason == "native_approval_request")
    });
    assert_eq!(expected_pending.len(), 3);
    assert!(expected_pending.iter().any(|(source, event, reason)| {
        source == CONTROL && event == REQUEST_EVENT && reason == "native_approval_request"
    }));

    fs::write(root.join(SELECTED), "observability=closed-without-decision")
        .expect("close only the selected source's approval request");
    let closed = collect("c-368b", 1, 0);
    assert_eq!(closed.len(), waiting.len() + 1);
    assert!(waiting.iter().all(|row| closed.contains(row)));
    assert!(
        !closed
            .iter()
            .any(|row| matches!(row.kind, ObservationKind::PermissionDecision(_)))
    );
    let request = waiting
        .iter()
        .find(|row| row.harness_id.as_str() == SELECTED && row.event_id == REQUEST_EVENT)
        .expect("admitted approval request");
    let closure = closed
        .iter()
        .find(|row| row.harness_id.as_str() == SELECTED && row.event_id == CLOSURE_EVENT)
        .expect("admitted closure");
    for (row, state) in [
        (request, NativeRequestState::Requested),
        (closure, NativeRequestState::Closed),
    ] {
        assert_eq!(
            row.kind,
            ObservationKind::NativeRequest(NativeRequest {
                request_id: REQUEST_ID.into(),
                request_kind: NativeRequestKind::Approval,
                state,
            })
        );
    }
    assert_eq!(closure.identity, request.identity);
    assert!(closure.observed_at_unix_ns > request.observed_at_unix_ns);
    assert_eq!(pending(), expected_pending);

    assert_eq!(collect("c-368b", 0, 0), closed);
    assert_eq!(pending(), expected_pending);
    fs::remove_dir_all(root).expect("remove standalone closure directory");
}

#[cfg(unix)]
#[test]
fn catalog_rejects_unsupported_observation_format_before_creating_database() {
    let Some((host, adapter)) = standalone_harness_paths() else {
        return;
    };
    let root = temporary_directory();
    let config = standalone_collection_config(
        &root,
        &host,
        &adapter,
        "agenturm-observations/999",
        &[("harness.standalone", "tokens=42\n")],
    );
    let database = root.join("agenturm.sqlite");
    let output = collect_once(&config, &database);
    let error = std::str::from_utf8(&output.stderr).expect("collection error is UTF-8");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        error.contains("unsupported observation format for fixture.standalone-harness"),
        "{error}"
    );
    assert!(!database.exists());
    fs::remove_dir_all(root).expect("remove standalone fixture directory");
}

#[cfg(unix)]
#[test]
fn version_two_catalog_runs_a_pinned_real_pi_process() {
    let (Ok(plugin_host), Ok(pi_adapter)) = (
        std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("skipping real catalog test: set plugin host and Pi adapter paths");
        return;
    };
    let hash = Command::new("sha256sum")
        .arg(&pi_adapter)
        .output()
        .expect("hash Pi adapter")
        .stdout;
    let sha256 = String::from_utf8(hash)
        .expect("sha256sum output is UTF-8")
        .split_whitespace()
        .next()
        .expect("sha256sum emits a digest")
        .to_owned();
    let root = temporary_directory();
    fs::create_dir_all(&root).expect("create fixture directory");
    let source = root.join("pi.jsonl");
    fs::write(
        &source,
        concat!(
            "{\"type\":\"session\",\"id\":\"catalog-session\"}\n",
            "{\"type\":\"message\",\"id\":\"user-1\",\"timestamp\":\"2026-11-20T11:59:59Z\",\"message\":{\"role\":\"user\",\"content\":\"private prompt must not reach the extension\"}}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"aborted\",\"usage\":{\"input\":8,\"output\":3,\"cost\":{\"output\":7,\"total\":0.001230000000000001}},\"content\":[{\"type\":\"toolCall\",\"id\":\"call-1\",\"name\":\"read\"}]}}\n"
        ),
    )
    .expect("write Pi fixture");
    let catalog_path = root.join("plugins.json");
    let catalog = serde_json::json!({
        "version": 1,
        "plugins": [{
            "plugin_id": "example.rust-pi-harness",
            "adapter": pi_adapter,
            "sha256": sha256,
            "protocol": 1,
            "features": ["source-adapter/1", "configured-root/1"]
        }]
    });
    fs::write(&catalog_path, serde_json::to_vec(&catalog).unwrap()).expect("write plugin catalog");
    let config_path = root.join("sources.json");
    let config = serde_json::json!({
        "version": 2,
        "plugin_host": plugin_host,
        "plugin_catalog": "plugins.json",
        "sources": [{
            "plugin_id": "example.rust-pi-harness",
            "source_root": source,
            "source_id": "harness.pi"
        }]
    });
    fs::write(&config_path, serde_json::to_vec(&config).unwrap()).expect("write config");
    let database = root.join("agenturm.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "collect",
            "--config",
            config_path.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ])
        .output()
        .expect("run catalog-backed collection");
    assert!(
        output.status.success(),
        "catalog-backed process failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("harness.pi: committed 7 observation(s)")
    );
    let snapshot = execute_inspect(&database).expect("reopen catalog-backed history");
    assert_eq!(snapshot.observations.len(), 7);
    let cost = snapshot
        .observations
        .iter()
        .find(|row| matches!(row.kind, agenturm_kernel::ObservationKind::ReportedCost(_)))
        .expect("durable Pi assistant cost");
    let agenturm_kernel::ObservationKind::ReportedCost(amount) = &cost.kind else {
        unreachable!();
    };
    let origin = amount.native_origin.expect("native assistant provenance");
    assert_eq!(origin.basis, agenturm_kernel::NativeCostBasis::Estimate);
    assert!(origin.rounded);
    assert_eq!((&*amount.currency, amount.nanounits), ("USD", 1_230_000));
    assert_eq!(cost.identity.turn_id.as_deref(), Some("user-1"));
    assert!(snapshot.observations.iter().any(|row| {
        Some(row.event_id.as_str()) == cost.identity.operation_id.as_deref()
            && row.revision == cost.revision
            && row.identity.turn_id == cost.identity.turn_id
            && matches!(&row.kind, agenturm_kernel::ObservationKind::Message { role } if role == "assistant")
    }));
    assert!(snapshot.observations.iter().any(|observation| {
        observation.identity.session_id.as_deref() == Some("catalog-session")
            && observation.kind
                == agenturm_kernel::ObservationKind::Lifecycle {
                    state: "interrupted".into(),
                    reason_code: Some("pi_stop_aborted".into()),
                }
    }));
    assert!(
        !format!("{:?}", snapshot.observations)
            .contains("private prompt must not reach the extension")
    );
    drop(snapshot);
    let store = Store::open_read_only(&database).expect("open read-only durable store");
    let mut app = AgenturmApp::default_composition();
    app.install_plugin(LifecycleExtensionPlugin)
        .expect("install independent capability and pane package");
    let projected = app.refresh_history_query(&store, ObservationQuery::latest(32));
    assert!(projected.failures.is_empty());
    assert_eq!(
        projected.metrics
            [&agenturm_kernel::ExtensionId::parse("capability.example.lifecycle").unwrap()][1]
            .value,
        "1"
    );
    let pane =
        &projected.panes[&agenturm_kernel::ExtensionId::parse("pane.example.lifecycle").unwrap()];
    assert_eq!(pane.title, "Lifecycle by source");
    assert_eq!(pane.rows[0].label, "harness.pi");
    assert_eq!(pane.rows[0].value, "2 total · 1 interrupted");
    assert!(
        projected
            .panes
            .contains_key(&agenturm_kernel::ExtensionId::parse("pane.overview").unwrap())
    );
    let model = UiModel::from_snapshot(projected);
    assert_eq!(model.selected_title(), Some("Lifecycle by source"));
    fs::remove_dir_all(root).expect("remove fixture directory");
}

#[cfg(unix)]
fn fixture_otlp_port() -> String {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string()
}

#[cfg(unix)]
#[test]
fn configured_watch_retries_startup_failure_and_shuts_down_on_interrupt() {
    let (Ok(plugin_host), Ok(pi_adapter)) = (
        std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("skipping real watch test: set plugin host and Pi adapter paths");
        return;
    };
    let root = temporary_directory();
    fs::create_dir_all(&root).expect("create fixture directory");
    let source = root.join("pi.jsonl");
    fs::write(
        &source,
        concat!(
            "{\"type\":\"session\",\"id\":\"watch-session\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"stop\",\"usage\":{\"input\":8,\"output\":3},\"content\":[]}}\n"
        ),
    )
    .expect("write Pi watch fixture");
    let config_path = root.join("sources.json");
    let delayed_adapter = root.join("pi-adapter-delayed");
    let config = serde_json::json!({
        "version": 1,
        "plugin_host": plugin_host,
        "sources": [{
            "plugin_id": "example.rust-pi-harness",
            "adapter": delayed_adapter,
            "source_root": source,
            "source_id": "harness.pi"
        }]
    });
    fs::write(&config_path, serde_json::to_vec(&config).unwrap()).expect("write config");
    let database = root.join("agenturm.sqlite");
    let mut child = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "collect",
            "--config",
            config_path.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
            "--watch",
            "--interval-ms",
            "100",
        ])
        .env("AGENTURM_OTLP_PORT", fixture_otlp_port())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start foreground collector");

    let stdout = child.stdout.take().expect("capture collector stdout");
    let (line_sender, line_receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line_sender.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut report_lines = Vec::new();
    let mut installed_adapter = false;
    let mut committed_reports = 0;
    while committed_reports < 2 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let line = if remaining.is_zero() {
            None
        } else {
            line_receiver.recv_timeout(remaining).ok()
        };
        let Some(line) = line else {
            let _ = child.kill();
            reader.join().expect("join collector output reader");
            let output = child
                .wait_with_output()
                .expect("read failed collector output");
            panic!(
                "collector did not produce two reports before deadline; lines={report_lines:?}; stderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        if line.starts_with("harness.pi: startup failed:") && !installed_adapter {
            std::os::unix::fs::symlink(&pi_adapter, &delayed_adapter)
                .expect("make Pi adapter available after startup failure");
            installed_adapter = true;
        }
        if line.starts_with("harness.pi: committed ")
            || line.starts_with("harness.pi: replay confirmed ")
        {
            committed_reports += 1;
        }
        report_lines.push(line);
    }
    let signal = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    if !signal.is_ok_and(|status| status.success()) {
        let _ = child.kill();
        let _ = child.wait();
        panic!("send interrupt signal to collector");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while child.try_wait().expect("poll collector process").is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if child
        .try_wait()
        .expect("check collector shutdown")
        .is_none()
    {
        let _ = child.kill();
        let _ = child.wait();
        panic!("collector did not stop after interrupt");
    }
    reader.join().expect("join collector output reader");
    report_lines.extend(line_receiver.try_iter());
    let output = child.wait_with_output().expect("read collector output");
    assert_eq!(output.status.code(), Some(1));
    let stdout = report_lines.join("\n");
    assert!(
        installed_adapter,
        "watch reported the initial startup failure"
    );
    assert!(stdout.contains("harness.pi: committed 3 observation(s)"));
    assert!(committed_reports >= 2);
    assert!(stdout.contains("Stopped after"));

    let snapshot = execute_inspect(&database).expect("reopen watch history");
    assert_eq!(snapshot.observations.len(), 3);
    assert_eq!(
        snapshot.observations[0].identity.session_id.as_deref(),
        Some("watch-session")
    );
    drop(snapshot);
    fs::remove_dir_all(root).expect("remove fixture directory");
}

#[cfg(unix)]
#[test]
fn configured_watch_exits_cleanly_on_terminate_between_cycles() {
    let (Ok(plugin_host), Ok(pi_adapter)) = (
        std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var("AGENTURM_RUNTIME_PI_ADAPTER"),
    ) else {
        eprintln!("skipping real watch shutdown test: set plugin host and Pi adapter paths");
        return;
    };
    let root = temporary_directory();
    fs::create_dir_all(&root).expect("create fixture directory");
    let source = root.join("pi.jsonl");
    fs::write(
        &source,
        concat!(
            "{\"type\":\"session\",\"id\":\"terminate-session\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"stop\",\"usage\":{\"input\":8,\"output\":3},\"content\":[]}}\n"
        ),
    )
    .expect("write Pi fixture");
    let config_path = root.join("sources.json");
    let config = serde_json::json!({
        "version": 1,
        "plugin_host": plugin_host,
        "sources": [{
            "plugin_id": "example.rust-pi-harness",
            "adapter": pi_adapter,
            "source_root": source,
            "source_id": "harness.pi"
        }]
    });
    fs::write(&config_path, serde_json::to_vec(&config).unwrap()).expect("write config");
    let database = root.join("agenturm.sqlite");
    let mut child = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "collect",
            "--config",
            config_path.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
            "--watch",
            "--interval-ms",
            "1000",
        ])
        .env("AGENTURM_OTLP_PORT", fixture_otlp_port())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start foreground collector");

    let stdout = child.stdout.take().expect("capture collector stdout");
    let (line_sender, line_receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line_sender.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut report_lines = Vec::new();
    let mut successful_reports = 0;
    while successful_reports < 2 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let line = if remaining.is_zero() {
            None
        } else {
            line_receiver.recv_timeout(remaining).ok()
        };
        let Some(line) = line else {
            let _ = child.kill();
            let _ = child.wait();
            reader.join().expect("join collector output reader");
            panic!("healthy collector did not produce two reports");
        };
        if line.starts_with("harness.pi: committed ")
            || line.starts_with("harness.pi: replay confirmed ")
        {
            successful_reports += 1;
        }
        report_lines.push(line);
    }
    #[cfg(target_os = "linux")]
    let competing_writer = collect_once(&config_path, &database);
    let signal = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    if !signal.is_ok_and(|status| status.success()) {
        let _ = child.kill();
        let _ = child.wait();
        reader.join().expect("join collector output reader");
        panic!("send SIGTERM to collector");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while child.try_wait().expect("poll collector process").is_none()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    if child
        .try_wait()
        .expect("check collector shutdown")
        .is_none()
    {
        let _ = child.kill();
        let _ = child.wait();
        reader.join().expect("join collector output reader");
        panic!("collector did not stop after SIGTERM");
    }
    reader.join().expect("join collector output reader");
    report_lines.extend(line_receiver.try_iter());
    let output = child.wait_with_output().expect("read collector output");
    assert!(output.status.success());
    #[cfg(target_os = "linux")]
    {
        let error = String::from_utf8_lossy(&competing_writer.stderr);
        assert_eq!(competing_writer.status.code(), Some(1), "{error}");
        assert!(
            error.contains("collector writer lease unavailable"),
            "{error}"
        );
    }
    let stdout = report_lines.join("\n");
    assert!(stdout.contains("Stopped after"));
    assert!(!stdout.contains("cancelled by shutdown"));
    let snapshot = execute_inspect(&database).expect("reopen watch history");
    assert_eq!(snapshot.observations.len(), 3);
    assert_eq!(
        snapshot.observations[0].identity.session_id.as_deref(),
        Some("terminate-session")
    );
    drop(snapshot);
    fs::remove_dir_all(root).expect("remove fixture directory");
}

#[test]
fn configured_collection_admits_pi_and_codex_together_and_reopens_history() {
    let (Ok(plugin_host), Ok(pi_adapter), Ok(codex_adapter)) = (
        std::env::var("AGENTURM_RUNTIME_PLUGIN_HOST"),
        std::env::var("AGENTURM_RUNTIME_PI_ADAPTER"),
        std::env::var("AGENTURM_RUNTIME_CODEX_ADAPTER"),
    ) else {
        eprintln!(
            "skipping configured collection process test: set plugin host, Pi adapter, and Codex adapter paths"
        );
        return;
    };
    let root = temporary_directory();
    fs::create_dir_all(&root).expect("create fixture directory");
    let pi_source = root.join("pi.jsonl");
    let codex_source = root.join("codex.jsonl");
    fs::write(
        &pi_source,
        concat!(
            "{\"type\":\"session\",\"id\":\"pi-session\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{\"role\":\"assistant\",\"stopReason\":\"toolUse\",\"usage\":{\"input\":8,\"output\":3},\"content\":[{\"type\":\"toolCall\",\"id\":\"call-1\",\"name\":\"read\"}]}}\n"
        ),
    )
    .expect("write Pi fixture");
    fs::write(
        &codex_source,
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-session\"}}\n",
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"turn-1\"}}\n",
            "{\"type\":\"token_usage_record\",\"timestamp\":\"2026-11-20T12:00:02Z\",\"payload\":{\"type\":\"token_usage_record\",\"turn_id\":\"turn-1\",\"response_id\":\"response-1\",\"usage\":{\"input_tokens\":7,\"output_tokens\":3,\"total_tokens\":10}}}\n"
        ),
    )
    .expect("write Codex fixture");

    let config_path = root.join("sources.json");
    let config = serde_json::json!({
        "version": 1,
        "plugin_host": plugin_host,
        "sources": [
            {
                "plugin_id": "example.rust-pi-harness",
                "adapter": pi_adapter,
                "source_root": pi_source,
                "source_id": "harness.pi"
            },
            {
                "plugin_id": "example.rust-codex-harness",
                "adapter": codex_adapter,
                "source_root": codex_source,
                "source_id": "harness.codex"
            },
            {
                "plugin_id": "example.rust-missing-harness",
                "adapter": root.join("missing-adapter"),
                "source_root": root.join("missing-source"),
                "source_id": "harness.broken"
            }
        ]
    });
    fs::write(&config_path, serde_json::to_vec(&config).unwrap()).expect("write config");
    let database = root.join("agenturm.sqlite");
    let output = Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args([
            "collect",
            "--config",
            config_path.to_str().unwrap(),
            "--db",
            database.to_str().unwrap(),
        ])
        .output()
        .expect("run configured collection CLI");
    assert_eq!(output.status.code(), Some(1));
    let summary = String::from_utf8(output.stdout).expect("collection output is UTF-8");
    assert!(summary.contains("3 sources checked; 1 source failure; 0 global failures"));
    assert!(summary.contains("harness.pi: committed 4 observation(s)"));
    assert!(summary.contains("harness.codex: committed 2 observation(s)"));
    assert!(summary.contains("harness.broken: startup failed:"));
    assert!(summary.contains("ACK sent=true"));

    let snapshot = execute_inspect(&database).expect("reopen committed collection history");
    assert_eq!(snapshot.observations.len(), 6);
    assert_eq!(
        snapshot
            .observations
            .iter()
            .filter(|row| matches!(row.kind, agenturm_kernel::ObservationKind::Tool { .. }))
            .count(),
        1
    );
    assert_eq!(
        snapshot
            .observations
            .iter()
            .filter(|row| matches!(row.kind, agenturm_kernel::ObservationKind::Lifecycle { .. }))
            .count(),
        2
    );
    let session_ids = snapshot
        .observations
        .iter()
        .filter_map(|observation| observation.identity.session_id.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(session_ids, ["codex-session", "pi-session"].into());
    assert!(snapshot.failures.is_empty());

    drop(snapshot);
    fs::remove_dir_all(root).expect("remove fixture directory");
}
