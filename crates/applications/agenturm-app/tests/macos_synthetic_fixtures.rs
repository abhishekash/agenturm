#[path = "support/macos_fixtures.rs"]
mod macos_fixtures;

use agenturm_app::AgenturmApp;
use agenturm_kernel::{
    ExtensionId, Harness, ObservationIdentity, ObservationKind, ObservationScope, RawObservation,
};
use macos_fixtures::*;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn factory_is_deterministic_across_two_roots() {
    let first = FixtureRoot::build();
    let second = FixtureRoot::build();
    assert_eq!(
        first.text_snapshot(),
        second.text_snapshot(),
        "generated text sources must be identical across roots"
    );
    for provider in ["codex", "opencode"] {
        assert_eq!(
            first.sqlite_dump(provider),
            second.sqlite_dump(provider),
            "{provider} SQLite rows must be identical across roots"
        );
    }

    let providers = first.providers();
    assert_eq!(providers.len(), 5);
    let sentinels: HashSet<&str> = providers.iter().map(|entry| entry.sentinel).collect();
    assert_eq!(sentinels.len(), 5, "each provider needs a unique sentinel");
    for entry in &providers {
        assert!(entry.prompt.contains(entry.sentinel));
        let source = first.source_root(entry.provider);
        assert!(
            source.is_file(),
            "missing {} source {source:?}",
            entry.provider
        );
        if entry.provider == "opencode" {
            let dump = first.sqlite_dump("opencode").join("\n");
            assert!(
                dump.contains(entry.prompt),
                "opencode prompt missing from DB rows"
            );
            assert!(dump.contains(entry.title.unwrap()));
        } else {
            let text = fs::read_to_string(&source).unwrap();
            assert!(
                text.contains(entry.prompt),
                "{} prompt missing",
                entry.provider
            );
            if let Some(title) = entry.title {
                if entry.provider == "codex" {
                    assert!(first.sqlite_dump("codex").join("\n").contains(title));
                } else {
                    assert!(text.contains(title), "{} title missing", entry.provider);
                }
            }
        }
    }
    // The duplicate session ID stays scoped to its own source.
    let codex = first.provider("codex");
    let claude = first.provider("claude");
    assert_eq!(codex.session_id, DUPLICATE_SESSION_ID);
    assert_eq!(claude.session_id, DUPLICATE_SESSION_ID);
    assert_ne!(codex.prompt, claude.prompt);
    assert!(first.history_db().starts_with(first.root()));
    assert!(first.kiro_worker_root().is_file());
    // Unnamed sessions exist alongside titled ones.
    assert!(first.pi_unnamed_root().is_file());
    assert!(
        first
            .sqlite_dump("opencode")
            .iter()
            .any(|row| row.contains(OPENCODE_UNNAMED_SESSION))
    );
}

#[test]
fn golden_manifest_matches_factory() {
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(manifest_path()).expect("read golden manifest"))
            .expect("parse golden manifest");
    assert_eq!(manifest["fixture_set"], "macos-synthetic-p003");
    assert_eq!(manifest["workspace_suffix"], WORKSPACE_SUFFIX);
    assert_eq!(manifest["duplicate_session_id"], DUPLICATE_SESSION_ID);
    assert_eq!(
        manifest["synthetic_registration"]["plugin_id"],
        SYNTHETIC_PLUGIN_ID
    );
    let fixture = FixtureRoot::build();
    let entries = manifest["providers"]
        .as_array()
        .expect("manifest providers");
    assert_eq!(entries.len(), 5);
    for entry in entries {
        let provider = entry["provider"].as_str().unwrap();
        let expected = fixture.provider(provider);
        assert_eq!(entry["plugin_id"], expected.plugin_id);
        assert_eq!(entry["source_id"], expected.source_id);
        assert_eq!(entry["session_id"], expected.session_id);
        assert_eq!(entry["prompt"], expected.prompt);
        assert_eq!(entry["sentinel"], expected.sentinel);
        assert_eq!(entry["source_relative"], expected.source_relative);
        match (entry["title"].as_str(), expected.title) {
            (Some(manifest_title), Some(factory_title)) => {
                assert_eq!(manifest_title, factory_title)
            }
            (None, None) => {}
            other => panic!("{provider} title mismatch: {other:?}"),
        }
    }
    let prompts_101 = &manifest["prompts_101"];
    assert_eq!(prompts_101["count"], 101);
    assert_eq!(prompts_101["tie_indices"], json!([50, 51]));
}

#[test]
fn variants_have_the_expected_file_effects() {
    let base = FixtureRoot::build();
    let base_pi = fs::read(base.source_root("pi")).unwrap();

    let missing = base.variant_missing_source();
    assert!(!missing.source_root("claude").exists());
    assert!(missing.source_root("pi").is_file());

    let wrong_worker = base.variant_wrong_worker();
    let text = fs::read_to_string(wrong_worker.source_root("pi")).unwrap();
    assert!(text.contains("wrong-worker-003"), "{text}");

    let tail = base.variant_tail_beyond_cursor();
    assert!(
        fs::metadata(tail.source_root("pi")).unwrap().len() < base_pi.len() as u64,
        "truncated pi source must shrink"
    );

    let replaced = base.variant_replaced_db();
    assert_ne!(
        replaced.sqlite_dump("opencode"),
        base.sqlite_dump("opencode"),
        "replaced OpenCode DB must differ"
    );
    assert!(
        replaced
            .sqlite_dump("opencode")
            .join("\n")
            .contains("Replaced database title")
    );

    #[cfg(unix)]
    {
        let symlink = base.variant_symlink_source();
        let metadata = fs::symlink_metadata(symlink.source_root("pi")).unwrap();
        assert!(metadata.file_type().is_symlink());
    }

    let invalid = base.variant_invalid_utf8();
    let bytes = fs::read(invalid.source_root("pi")).unwrap();
    assert!(String::from_utf8(bytes).is_err());

    let mutated = base.variant_same_length_mutation();
    let mutated_bytes = fs::read(mutated.source_root("pi")).unwrap();
    assert_eq!(
        mutated_bytes.len(),
        base_pi.len(),
        "mutation must keep length"
    );
    assert_ne!(mutated_bytes, base_pi);
    assert!(String::from_utf8_lossy(&mutated_bytes).contains("PI_SENTINEL_55d9"));

    let oversized = base.variant_oversized_header();
    let text = fs::read_to_string(oversized.source_root("codex")).unwrap();
    assert!(text.lines().next().unwrap().len() > 1024 * 1024);

    let many = base.prompts_101();
    let text = fs::read_to_string(many.source_root("pi")).unwrap();
    let mut seen = Vec::new();
    for line in text.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["message"]["role"] == "user" {
            seen.push((
                row["id"].as_str().unwrap().to_owned(),
                row["timestamp"].clone(),
            ));
        }
    }
    assert_eq!(seen.len(), 101);
    let ids: Vec<&str> = seen.iter().map(|(id, _)| id.as_str()).collect();
    let expected = expected_101_turn_ids();
    assert_eq!(ids, expected.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(
        seen[50].1, seen[51].1,
        "indices 50 and 51 must share a timestamp (time tie)"
    );
}

#[test]
fn cleanup_removes_only_the_generated_root() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sibling = std::env::temp_dir().join(format!(
        "agenturm-macos-fixtures-sibling-{}-{nonce}",
        std::process::id()
    ));
    fs::write(&sibling, "keep me").unwrap();
    let root_path = {
        let fixture = FixtureRoot::build();
        fixture.root().to_path_buf()
    };
    assert!(!root_path.exists(), "dropped fixture root must be removed");
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "keep me");
    fs::remove_file(sibling).unwrap();
}

struct SyntheticHarness;

impl Harness for SyntheticHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(vec![RawObservation {
            event_id: "fixture.synthetic-003-session".into(),
            revision: 1,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(PI_SESSION.into()),
                worker_id: Some("fixture-worker-003".into()),
                turn_id: Some(PI_TURN.into()),
                operation_id: None,
            },
            observed_at_unix_ns: 1_795_176_000_000_000_000,
            kind: ObservationKind::Lifecycle {
                state: "running".into(),
                reason_code: None,
            },
        }])
    }
}

#[test]
fn synthetic_registration_with_unfamiliar_plugin_id_uses_normal_registration() {
    let fixture = FixtureRoot::build();
    let registration = fixture.synthetic_registration_json();
    assert_eq!(registration["plugin_id"], SYNTHETIC_PLUGIN_ID);
    let plugin_id = ExtensionId::parse(SYNTHETIC_PLUGIN_ID).unwrap();
    let mut app = AgenturmApp::empty_composition();
    app.register_harness(plugin_id.clone(), SyntheticHarness)
        .expect("register unfamiliar synthetic harness");
    let snapshot = app.refresh();
    assert_eq!(snapshot.observations.len(), 1);
    assert_eq!(snapshot.observations[0].harness_id, plugin_id);
    assert!(app.register_harness(plugin_id, SyntheticHarness).is_err());
}

#[test]
fn opencode_proof_is_rejected_after_database_replacement() {
    let base = FixtureRoot::build();
    let path = base.source_root("opencode");
    let batch = agenturm_opencode_harness::poll(&path, "harness.opencode", "", 256, 1_048_576)
        .expect("poll synthetic opencode database");
    let wire = batch.to_string();
    assert!(
        !wire.contains(OPENCODE_PROMPT),
        "poll wire must not leak prompt text: {wire}"
    );
    assert!(!wire.contains(OPENCODE_SENTINEL));
    let cursor = batch["cursor"].as_str().expect("poll cursor").to_owned();
    assert!(!cursor.is_empty());
    let records = batch["records"].as_array().expect("poll records");
    assert!(!records.is_empty(), "poll must admit the synthetic rows");

    // The exact committed user row proves through the harness API.
    let observed_of = |record: &Value| {
        record["time_ns"]
            .as_u64()
            .or_else(|| {
                record["time_ns"]
                    .as_str()
                    .and_then(|text| text.parse().ok())
            })
            .or_else(|| record["observed_at_unix_ns"].as_u64())
            .or_else(|| {
                record["observed_at_unix_ns"]
                    .as_str()
                    .and_then(|text| text.parse().ok())
            })
            .unwrap_or(0)
    };
    // Admitted prompt digests ride in the oc6 checkpoint suffix.
    let admitted_proof = {
        let fields: Vec<&str> = cursor.split(':').collect();
        let proofs = fields.get(5..).unwrap_or(&[]);
        format!("oc5:{}", proofs.join(":"))
    };
    let mut proven = None;
    let mut proven_record = None;
    for record in records {
        if record["identity"]["session_id"] != OPENCODE_SESSION {
            continue;
        }
        let evidence = agenturm_opencode_harness::UserPromptEvidence {
            event_id: record["event_id"].as_str().unwrap_or_default(),
            turn_id: record["identity"]["turn_id"].as_str().unwrap_or_default(),
            revision: record["revision"].as_u64().unwrap_or(0) as u32,
            observed_at_unix_ns: observed_of(record),
            admitted_proof: Some(admitted_proof.as_str()),
        };
        if evidence.event_id.is_empty() || evidence.turn_id.is_empty() {
            continue;
        }
        if let Ok(result) = agenturm_opencode_harness::prove_user_prompts(
            &path,
            &cursor,
            OPENCODE_SESSION,
            &[evidence],
        ) && !result.texts.is_empty()
        {
            proven = Some(result);
            proven_record = Some(record.clone());
            break;
        }
    }
    let proven = proven.expect("committed opencode user row must prove");
    assert!(
        proven.texts.values().any(|text| text == OPENCODE_PROMPT),
        "proven texts must contain the exact prompt: {:?}",
        proven.texts
    );
    let record = proven_record.expect("proven record retained");
    let event_id = record["event_id"].as_str().unwrap().to_owned();

    // After the database is replaced, the old cursor/proof must not verify
    // the retained row, even though a fresh poll would sweep the new file.
    let replaced = base.variant_replaced_db();
    let replaced_path = replaced.source_root("opencode");
    let evidence = agenturm_opencode_harness::UserPromptEvidence {
        event_id: &event_id,
        turn_id: record["identity"]["turn_id"].as_str().unwrap_or_default(),
        revision: record["revision"].as_u64().unwrap_or(0) as u32,
        observed_at_unix_ns: observed_of(&record),
        admitted_proof: Some(admitted_proof.as_str()),
    };
    assert!(
        agenturm_opencode_harness::prove_user_prompts(
            &replaced_path,
            &cursor,
            OPENCODE_SESSION,
            &[evidence],
        )
        .is_err(),
        "proof against a replaced database must be rejected"
    );
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(args)
        .output()
        .unwrap()
}

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn runtime_adapter(provider: &str) -> Option<(std::ffi::OsString, std::ffi::OsString)> {
    let host = std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST")?;
    let adapter = std::env::var_os(format!(
        "AGENTURM_RUNTIME_{}_ADAPTER",
        provider.to_ascii_uppercase()
    ))?;
    Some((host, adapter))
}

#[cfg(unix)]
#[test]
fn configured_collection_proves_exact_prompts_and_denies_wrong_sessions() {
    let fixture = FixtureRoot::build();
    let mut collected = 0;
    for entry in fixture.providers() {
        let Some((host, adapter)) = runtime_adapter(entry.provider) else {
            eprintln!(
                "skipping {} collection: adapter env not set",
                entry.provider
            );
            continue;
        };
        collected += 1;
        let (config, db) =
            fixture.write_collection_config(entry.provider, Path::new(&host), Path::new(&adapter));
        let (config_arg, db_arg) = (config.to_str().unwrap(), db.to_str().unwrap());
        let collect = checked(run(&["collect", "--config", config_arg, "--db", db_arg]));
        assert!(collect.contains("ACK sent=true"), "{collect}");
        let query = checked(run(&["query", "--db", db_arg]));
        assert!(
            !query.contains(entry.prompt),
            "{} prompt leaked into query",
            entry.provider
        );
        assert!(!query.contains(entry.sentinel));
        let history: Value = serde_json::from_str(&query).unwrap();
        assert!(
            history["observations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["identity"]["session_id"] == entry.session_id),
            "{} collection must admit session {}",
            entry.provider,
            entry.session_id
        );
        if entry.provider == "opencode" {
            // Wrong-session approval probes are provider-specific; the OpenCode
            // prompt proof is covered by the poll-cursor test above.
            continue;
        }
        let content = |action: &str, args: &[&str]| {
            let mut command = vec![
                "content",
                action,
                "--db",
                db_arg,
                "--source-id",
                entry.source_id,
            ];
            command.extend_from_slice(args);
            run(&command)
        };
        checked(content("revoke", &[]));
        let list = content(
            "list",
            &["--config", config_arg, "--session-id", entry.session_id],
        );
        let references: Value = serde_json::from_str(&checked(list)).unwrap();
        let rows = references.as_array().unwrap();
        assert_eq!(rows.len(), 1, "{} exact prompt rows", entry.provider);
        let preview = checked(content(
            "preview",
            &[
                "--config",
                config_arg,
                "--event-id",
                rows[0]["event_id"].as_str().unwrap(),
                "--revision",
                &rows[0]["revision"].to_string(),
            ],
        ));
        assert_eq!(
            preview,
            format!("{:?}\n", entry.prompt),
            "{}",
            entry.provider
        );
        // Wrong worker/session denial: another session has no prompt rows.
        let wrong = checked(content(
            "list",
            &[
                "--config",
                config_arg,
                "--session-id",
                "another-session-003",
            ],
        ));
        assert_eq!(wrong, "[]\n", "{} wrong-session list", entry.provider);
    }
    if std::env::var_os("AGENTURM_RUNTIME_PLUGIN_HOST").is_some() {
        assert!(
            collected > 0,
            "plugin host set but no provider adapters resolved"
        );
    }
}

#[cfg(unix)]
#[test]
fn configured_collection_denies_mutated_tail_missing_and_oversized_sources() {
    // Same-length mutation after collection invalidates the Pi preview.
    if let Some((host, adapter)) = runtime_adapter("pi") {
        let fixture = FixtureRoot::build();
        let (config, db) =
            fixture.write_collection_config("pi", Path::new(&host), Path::new(&adapter));
        let (config_arg, db_arg) = (config.to_str().unwrap(), db.to_str().unwrap());
        checked(run(&["collect", "--config", config_arg, "--db", db_arg]));
        let list = |session: &str| {
            run(&[
                "content",
                "list",
                "--db",
                db_arg,
                "--source-id",
                "harness.pi",
                "--config",
                config_arg,
                "--session-id",
                session,
            ])
        };
        let references: Value = serde_json::from_str(&checked(list(PI_SESSION))).unwrap();
        let event_id = references[0]["event_id"].as_str().unwrap().to_owned();
        let path = fixture.source_root("pi");
        let mut bytes = fs::read(&path).unwrap();
        let needle = PI_SENTINEL.as_bytes();
        let at = bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap();
        bytes[at + needle.len() - 1] = b'9';
        fs::write(&path, &bytes).unwrap();
        let denied = run(&[
            "content",
            "preview",
            "--db",
            db_arg,
            "--source-id",
            "harness.pi",
            "--config",
            config_arg,
            "--event-id",
            &event_id,
            "--revision",
            "0",
        ]);
        assert!(!denied.status.success(), "mutated preview must fail");
        assert!(
            String::from_utf8_lossy(&denied.stderr).contains("no longer matches"),
            "{}",
            String::from_utf8_lossy(&denied.stderr)
        );
        // Tail beyond cursor: truncating the collected source denies listing.
        let tail_fixture = FixtureRoot::build();
        let (tconfig, tdb) =
            tail_fixture.write_collection_config("pi", Path::new(&host), Path::new(&adapter));
        let (tc, td) = (tconfig.to_str().unwrap(), tdb.to_str().unwrap());
        checked(run(&["collect", "--config", tc, "--db", td]));
        let tpath = tail_fixture.source_root("pi");
        let len = fs::metadata(&tpath).unwrap().len();
        fs::OpenOptions::new()
            .write(true)
            .open(&tpath)
            .unwrap()
            .set_len(len / 2)
            .unwrap();
        let denied_list = run(&[
            "content",
            "list",
            "--db",
            td,
            "--source-id",
            "harness.pi",
            "--config",
            tc,
            "--session-id",
            PI_SESSION,
        ]);
        assert!(
            !denied_list.status.success(),
            "truncated source must deny listing"
        );
    }
    // Missing Claude source fails configured collection for that source.
    if let Some((host, adapter)) = runtime_adapter("claude") {
        let missing = FixtureRoot::build().variant_missing_source();
        let (config, db) =
            missing.write_collection_config("claude", Path::new(&host), Path::new(&adapter));
        let output = run(&[
            "collect",
            "--config",
            config.to_str().unwrap(),
            "--db",
            db.to_str().unwrap(),
        ]);
        // A missing source is an empty admitted batch: nothing is committed.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("harness.claude: committed 0 observation(s)"),
            "missing source must admit nothing: {stdout}"
        );
        let query = checked(run(&["query", "--db", db.to_str().unwrap()]));
        assert!(
            !query.contains(CLAUDE_SESSION),
            "missing source must not record the session"
        );
    }
    // Oversized Codex header fails configured collection for that source.
    if let Some((host, adapter)) = runtime_adapter("codex") {
        let oversized = FixtureRoot::build().variant_oversized_header();
        let (config, db) =
            oversized.write_collection_config("codex", Path::new(&host), Path::new(&adapter));
        let output = run(&[
            "collect",
            "--config",
            config.to_str().unwrap(),
            "--db",
            db.to_str().unwrap(),
        ]);
        assert!(
            !output.status.success(),
            "oversized header collection must fail"
        );
    }
}
