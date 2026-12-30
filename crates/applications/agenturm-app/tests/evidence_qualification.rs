//! ER-12 integrated qualification tests.
//!
//! These tests exercise the integrated evidence contracts, configured plugin
//! path, artifact-aware receipt export, replay/revocation boundaries, exception
//! reduction, revision verification and native-return presentation from outside
//! the individual lane modules. Every input is synthetic metadata; no real
//! operator database, native provider transcript, network or current-worktree
//! observation is used.

#![cfg(unix)]

use agenturm_app::capability_report::report_with_configured;
use agenturm_kernel::artifact_revision::{
    ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
    ObservationArtifactRevisionOrigin as ArtifactOrigin, project_artifact_revisions,
};
use agenturm_kernel::evidence_contracts::{
    ArtifactLinkEvidence, ArtifactRevision, CaptureClass, CaptureClassCoverage, CaptureCoverage,
    CaptureReason, CaptureScope, CaptureState, EvidenceBasis,
};
use agenturm_kernel::exception_candidates::{
    ExceptionCategory, ExceptionKind, ExceptionScope, reduce_exception_candidates,
};
use agenturm_kernel::revision_verification::{
    AcknowledgementState, CompletionContradictionKind, ReviewerAcknowledgement, RevisionVerdict,
    apply_reviewer_acknowledgement, reduce_revision_verification,
};
use agenturm_kernel::work_summary::{
    ChangeEvidence, CheckFact, CheckResult, CoverageReason, CoverageState, EvidenceCoverage,
    FactRef, OutcomeState, OutcomeSummary, PendingRequestReason, PendingRequestSummary,
    ReportedChangeFact, ReportedChangesSummary, SourceSessionKey, SourceSessionSummary,
    SummaryValue, TurnWorkerKey, VerificationStatus, VerificationSummary,
    WORK_SUMMARY_CONTRACT_VERSION, WorkSummary, WorkSummaryScope,
};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationExtension, ObservationExtensionInput, ObservationIdentity,
    ObservationKind, ObservationQuery, ObservationScope, ObservationSelectionScope,
    ObservationStore, ReadSnapshot,
};
use agenturm_protocol::capability_report::ProviderCapabilityDescriptor;
use agenturm_protocol::observation::ObservationBatch;
use agenturm_runtime::{
    ExtensionDataGrant, ObservationV1Decoder, ProcessObservationExtension,
    ProcessObservationExtensionConfig, SourceBatchDecoder,
};
use agenturm_store::{ContentGrantScope, ContentKind, Store};
use agenturm_ui::{RequestEntry, RequestProof, ResumeRuntime, WorkAnchor, WorkflowResume};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const CANARY: &str = "fixture-payload-not-for-display";
const COMPATIBILITY_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/evidence_contracts/compatibility.json"
));
const CASES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/evidence_contracts/cases.json"
));
const CONFIGURED_PROVIDER_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/capability_report/configured_provider.json"
));
const SAMPLE_NATIVE_RECORD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/artifact_revision/native_record.jsonl"
));

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-er12-{label}-{}-{sequence}",
            std::process::id()
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        Self(fs::canonicalize(&path).unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn binary_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_agenturm"))
        .parent()
        .expect("agenturm binary has a parent directory")
        .to_path_buf()
}

fn required_binary(name: &str) -> PathBuf {
    let path = binary_dir().join(name);
    assert!(
        path.is_file(),
        "missing required built binary {}; build workspace binaries before running ER-12 qualification",
        path.display()
    );
    path
}

fn cli(home: &Path, args: &[&str]) -> Output {
    let temporary = home.join("tmp");
    let _ = fs::create_dir_all(&temporary);
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("TMPDIR", &temporary)
        .output()
        .expect("run agenturm cli")
}

fn cli_ok(home: &Path, args: &[&str]) -> String {
    let output = cli(home, args);
    assert!(
        output.status.success(),
        "command {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("cli stdout is utf-8")
}

fn write_json_lines(path: &Path, rows: &[Value]) {
    let body = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(path, format!("{body}\n")).unwrap();
}

fn configured_collection(
    root: &Path,
    sources: &[(&str, &str, &str, PathBuf)],
) -> (PathBuf, PathBuf) {
    let plugin_host = required_binary("agenturm-plugin-host");
    let mut plugins = Vec::new();
    let mut seen = BTreeSet::new();
    for (plugin_id, adapter_name, _, _) in sources {
        if !seen.insert((*plugin_id).to_owned()) {
            continue;
        }
        let adapter = required_binary(adapter_name);
        let digest = sha256_hex(&fs::read(&adapter).unwrap());
        plugins.push(json!({
            "plugin_id": plugin_id,
            "adapter": adapter,
            "protocol": 1,
            "sha256": digest,
            "features": ["source-adapter/1", "configured-root/1"],
            "observation_format": "agenturm-observations/1",
        }));
    }
    let catalog = root.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({"version": 1, "plugins": plugins})).unwrap(),
    )
    .unwrap();
    let entries = sources
        .iter()
        .map(|(plugin_id, _, source_id, source_root)| {
            json!({
                "plugin_id": plugin_id,
                "source_id": source_id,
                "source_root": source_root,
            })
        })
        .collect::<Vec<_>>();
    let config = root.join("sources.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": plugin_host,
            "plugin_catalog": catalog,
            "sources": entries,
        }))
        .unwrap(),
    )
    .unwrap();
    let db = root.join("history.sqlite");
    (config, db)
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("synthetic scratch path is utf-8")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompatibilityFixture {
    contract_version: u16,
    legacy_work_summary: Value,
    legacy_observation_batch: Value,
}

#[test]
fn legacy_payloads_and_capability_descriptors_stay_compatible_and_bounded() {
    let fixture: CompatibilityFixture =
        serde_json::from_str(COMPATIBILITY_JSON).expect("parse compatibility fixture");
    assert_eq!(fixture.contract_version, 1);

    let summary: WorkSummary =
        serde_json::from_value(fixture.legacy_work_summary.clone()).expect("legacy summary");
    assert_eq!(summary.contract_version, WORK_SUMMARY_CONTRACT_VERSION);
    assert_eq!(summary.scope.source_session.session_id, "legacy-session");
    assert_eq!(summary.task, SummaryValue::Unknown);
    assert_eq!(summary.evidence_coverage.state, CoverageState::Complete);
    let reencoded = serde_json::to_value(&summary).unwrap();
    let decoded: WorkSummary = serde_json::from_value(reencoded).unwrap();
    assert_eq!(decoded, summary);

    let mut unknown_summary = fixture.legacy_work_summary.clone();
    unknown_summary
        .as_object_mut()
        .unwrap()
        .insert("unknown_contract_field".into(), json!(CANARY));
    let error = serde_json::from_value::<WorkSummary>(unknown_summary)
        .unwrap_err()
        .to_string();
    assert!(!error.contains(CANARY));
    let mut unknown_coverage = fixture.legacy_work_summary.clone();
    unknown_coverage["evidence_coverage"]
        .as_object_mut()
        .unwrap()
        .insert("unknown_coverage_field".into(), json!(CANARY));
    let error = serde_json::from_value::<WorkSummary>(unknown_coverage)
        .unwrap_err()
        .to_string();
    assert!(!error.contains(CANARY));

    let batch: ObservationBatch =
        serde_json::from_value(fixture.legacy_observation_batch.clone()).expect("legacy batch");
    assert_eq!(batch.protocol(), 1);
    assert_eq!(batch.source_id, "harness.fixture.legacy");
    assert_eq!(batch.records.len(), 2);
    for (label, mutate) in [
        (
            "batch",
            Box::new(|value: &mut Value| {
                value
                    .as_object_mut()
                    .unwrap()
                    .insert("unknown_batch_field".into(), json!(CANARY));
            }) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "record",
            Box::new(|value: &mut Value| {
                value["records"][0]
                    .as_object_mut()
                    .unwrap()
                    .insert("unknown_record_field".into(), json!(CANARY));
            }),
        ),
        (
            "payload",
            Box::new(|value: &mut Value| {
                value["records"][0]["payload"]
                    .as_object_mut()
                    .unwrap()
                    .insert("unknown_payload_field".into(), json!(CANARY));
            }),
        ),
    ] {
        let mut mutated = fixture.legacy_observation_batch.clone();
        mutate(&mut mutated);
        let error = serde_json::from_value::<ObservationBatch>(mutated.clone())
            .expect_err("unknown field must fail closed")
            .to_string();
        assert!(!error.contains(CANARY), "{label} error leaked private text");
        let encoded_error = ObservationV1Decoder
            .decode_batch(&mutated.to_string(), "harness.fixture.legacy")
            .expect_err("runtime must reject unknown fields")
            .to_string();
        assert!(
            !encoded_error.contains(CANARY),
            "{label} runtime error leaked"
        );
    }

    let prepared = ObservationV1Decoder
        .decode_batch(
            &fixture.legacy_observation_batch.to_string(),
            "harness.fixture.legacy",
        )
        .expect("legacy payload decodes through normal runtime admission");
    assert_eq!(prepared.observations.len(), 2);
    assert!(
        prepared
            .observations
            .iter()
            .all(|row| { row.identity.session_id.as_deref() == Some("legacy-session") })
    );

    // ER-01 case fixture still rejects unknown fields without echoing private text.
    let cases: Value = serde_json::from_str(CASES_JSON).unwrap();
    let same = cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "same_revision_pass")
        .expect("same revision case");
    let revisions: Vec<ArtifactRevision> =
        serde_json::from_value(same["artifact_revisions"].clone()).unwrap();
    let links: Vec<ArtifactLinkEvidence> =
        serde_json::from_value(same["artifact_links"].clone()).unwrap();
    assert_eq!(
        links[0].exact_recorded_artifact(),
        Some(&revisions[0]),
        "recorded same-revision link stays exact"
    );
    let mut leaked = same["artifact_revisions"][0].clone();
    leaked
        .as_object_mut()
        .unwrap()
        .insert("raw_prompt".into(), json!(CANARY));
    let error = serde_json::from_value::<ArtifactRevision>(leaked)
        .unwrap_err()
        .to_string();
    assert!(!error.contains(CANARY));

    // ER-07 capability matrix registers the configured provider through the
    // normal descriptor registry and never promotes synthetic-only to live.
    let descriptor: ProviderCapabilityDescriptor =
        serde_json::from_str(CONFIGURED_PROVIDER_JSON).unwrap();
    let report = report_with_configured(std::slice::from_ref(&descriptor)).unwrap();
    assert_eq!(report.summary.providers, 6);
    assert_eq!(report.summary.live_qualified, 0);
    assert!(report.metadata_only);
    for output in [
        report.to_json_pretty().unwrap(),
        report.render_markdown(),
        report.render_html(),
    ] {
        assert!(!output.contains(CANARY));
        assert!(!output.contains("/tmp/"));
        assert!(!output.contains("\"provenance\": \"live_qualified\""));
    }
}

#[test]
fn configured_synthetic_extension_runs_through_the_process_boundary() {
    let executable = required_binary("agenturm-prompt-signals-extension");
    let extension = ProcessObservationExtension::new(ProcessObservationExtensionConfig {
        plugin_id: ExtensionId::parse("example.prompt-signals").unwrap(),
        executable,
        sha256: sha256_hex(
            &fs::read(required_binary("agenturm-prompt-signals-extension")).unwrap(),
        ),
        features: vec!["capability/1".into(), "ui-contribution/1".into()],
        grants: BTreeSet::from([ExtensionDataGrant::Usage, ExtensionDataGrant::MessageRole]),
    })
    .unwrap();
    let source = ExtensionId::parse("harness.fixture.er12").unwrap();
    let observations = [
        Observation {
            harness_id: source.clone(),
            event_id: "er12-message".into(),
            revision: 0,
            identity: ObservationIdentity::session("session-er12"),
            observed_at_unix_ns: 10,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        },
        Observation {
            harness_id: source,
            event_id: "er12-usage".into(),
            revision: 0,
            identity: ObservationIdentity::session("session-er12"),
            observed_at_unix_ns: 11,
            kind: ObservationKind::Usage {
                input_tokens: Some(31),
                output_tokens: Some(8),
                cache_read_tokens: None,
                cache_write_tokens: None,
                total_tokens: Some(39),
            },
        },
    ];
    let output = extension
        .evaluate(&ObservationExtensionInput {
            observations: &observations,
            snapshot_id: 3,
            observations_truncated: false,
            selection_scope: ObservationSelectionScope::Latest,
        })
        .unwrap();
    assert_eq!(output.metrics[0].value, "1");
    assert_eq!(output.metrics[2].value, "31");
    assert_eq!(output.pane.unwrap().title, "Prompt signals");
}

#[test]
fn configured_synthetic_harness_reports_exact_revision_and_private_export() {
    let scratch = Scratch::new("synthetic-harness");
    let source_root = scratch.0.join("sample-native.jsonl");
    fs::write(&source_root, SAMPLE_NATIVE_RECORD).unwrap();
    let source_id = "harness.zeta-sample-er12";
    let (config, db) = configured_collection(
        &scratch.0,
        &[(
            "example.rust-sample-harness",
            "agenturm-sample-harness",
            source_id,
            source_root,
        )],
    );
    let collected = cli_ok(
        &scratch.0,
        &[
            "collect",
            "--config",
            path_text(&config),
            "--db",
            path_text(&db),
        ],
    );
    assert!(collected.contains("ACK") || collected.contains("Committed"));
    assert!(!collected.contains(CANARY));

    {
        let store = Store::open_read_only(&db).unwrap();
        let page = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap();
        assert_eq!(page.observations.len(), 2);
        assert!(
            page.observations
                .iter()
                .all(|row| row.harness_id.as_str() == source_id)
        );
    }

    // Replaying the same configured collection leaves retained evidence unchanged.
    cli_ok(
        &scratch.0,
        &[
            "collect",
            "--config",
            path_text(&config),
            "--db",
            path_text(&db),
        ],
    );
    {
        let store = Store::open_read_only(&db).unwrap();
        let page = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap();
        assert_eq!(page.observations.len(), 2);
    }

    let receipt_dir = scratch.0.join("receipt");
    let review_json = cli_ok(
        &scratch.0,
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            source_id,
            "--session-id",
            "synthetic-session",
            "--turn-id",
            "turn-1",
            "--format",
            "json",
        ],
    );
    let receipt: Value = serde_json::from_str(&review_json).unwrap();
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    assert_eq!(
        receipt["revision_verification"]["scopes"][0]["artifact_links"][0]["fact"]["event_id"],
        "rust-sample:check-1"
    );

    let exported = cli_ok(
        &scratch.0,
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            source_id,
            "--session-id",
            "synthetic-session",
            "--turn-id",
            "turn-1",
            "--format",
            "html",
            "--output",
            path_text(&receipt_dir),
        ],
    );
    assert!(!exported.contains(CANARY));
    for name in ["review.json", "review.md", "review.html"] {
        let path = receipt_dir.join(name);
        assert!(path.is_file(), "missing exported {name}");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains(CANARY));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        fs::metadata(&receipt_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        fs::read_to_string(receipt_dir.join("review.md"))
            .unwrap()
            .contains("passed_for_recorded_revision")
    );
    assert!(
        fs::read_to_string(receipt_dir.join("review.html"))
            .unwrap()
            .contains("passed_for_recorded_revision")
    );
    let saved = fs::read(receipt_dir.join("review.json")).unwrap();
    let overwrite = cli(
        &scratch.0,
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            source_id,
            "--session-id",
            "synthetic-session",
            "--turn-id",
            "turn-1",
            "--format",
            "json",
            "--output",
            path_text(&receipt_dir),
        ],
    );
    assert!(
        !overwrite.status.success(),
        "receipt export must not overwrite"
    );
    assert_eq!(fs::read(receipt_dir.join("review.json")).unwrap(), saved);
}

fn pi_rows(turn: &str) -> Vec<Value> {
    let stamp = |seconds: u32| format!("2026-12-30T09:00:{seconds:02}.000Z");
    let message = |id: &str, at: u32, role: &str, extra: Value| {
        let mut value = json!({
            "type": "message",
            "id": id,
            "timestamp": stamp(at),
            "message": {"role": role},
        });
        for (key, nested) in extra.as_object().unwrap() {
            value["message"][key] = nested.clone();
        }
        value
    };
    vec![
        json!({
            "type": "session",
            "id": "session-er12-pi",
            "timestamp": stamp(0),
        }),
        message(turn, 1, "user", json!({"content": CANARY})),
        message(
            "check-er12-fail",
            2,
            "bashExecution",
            json!({
                "command": "cargo test -p checkout",
                "exitCode": 1,
                "cancelled": false,
                "output": CANARY,
            }),
        ),
        message(
            "check-er12-pass",
            3,
            "bashExecution",
            json!({
                "command": "cargo test -p checkout",
                "exitCode": 0,
                "cancelled": false,
            }),
        ),
        message(
            "edit-er12",
            4,
            "assistant",
            json!({
                "stopReason": "toolUse",
                "content": [{
                    "type": "toolCall",
                    "id": "edit-er12-call",
                    "name": "edit",
                    "arguments": {
                        "path": "src/checkout.rs",
                        "oldText": CANARY,
                        "newText": "updated",
                    },
                }],
            }),
        ),
        message(
            "complete-er12",
            5,
            "assistant",
            json!({"stopReason": "stop", "content": []}),
        ),
    ]
}

#[test]
fn configured_bundled_pi_harness_export_omits_private_canary_and_revokes_grant() {
    let scratch = Scratch::new("pi-export");
    let turn = "a44d1f21-17ec-46ad-9dce-2949e884417a";
    let source_root = scratch.0.join("pi-review.jsonl");
    write_json_lines(&source_root, &pi_rows(turn));
    let source_id = "harness.pi.er12-qual";
    let (config, db) = configured_collection(
        &scratch.0,
        &[
            (
                "example.rust-pi-harness",
                "agenturm-pi-harness",
                source_id,
                source_root,
            ),
            (
                "example.rust-claude-harness",
                "agenturm-claude-harness",
                "harness.claude.er12-qual",
                {
                    let path = scratch.0.join("claude-empty.jsonl");
                    fs::write(&path, "").unwrap();
                    path
                },
            ),
        ],
    );
    cli_ok(
        &scratch.0,
        &[
            "collect",
            "--config",
            path_text(&config),
            "--db",
            path_text(&db),
        ],
    );

    let queried = cli_ok(
        &scratch.0,
        &[
            "query",
            "--db",
            path_text(&db),
            "--harness-id",
            source_id,
            "--session-id",
            "session-er12-pi",
            "--limit",
            "50",
        ],
    );
    assert!(!queried.contains(CANARY));
    assert!(!queried.contains("src/checkout.rs"));
    assert!(!queried.contains("cargo test -p checkout"));

    let receipt_dir = scratch.0.join("pi-receipt");
    let exported = cli_ok(
        &scratch.0,
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            source_id,
            "--session-id",
            "session-er12-pi",
            "--turn-id",
            turn,
            "--format",
            "markdown",
            "--output",
            path_text(&receipt_dir),
        ],
    );
    assert!(!exported.contains(CANARY));
    for name in ["review.json", "review.md", "review.html"] {
        let text = fs::read_to_string(receipt_dir.join(name)).unwrap();
        assert!(!text.contains(CANARY), "{name} leaked private canary");
        assert!(!text.contains("src/checkout.rs"), "{name} leaked raw path");
        assert!(
            !text.contains("cargo test -p checkout"),
            "{name} leaked raw command"
        );
        assert!(
            !text.contains("Current worktree verified"),
            "{name} claimed current worktree verification"
        );
    }
    let receipt: Value =
        serde_json::from_slice(&fs::read(receipt_dir.join("review.json")).unwrap()).unwrap();
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    assert_ne!(
        receipt["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );

    let grants_before: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        grants_before, 0,
        "reading/exporting created a content grant"
    );
    let granted = cli_ok(
        &scratch.0,
        &[
            "content",
            "grant",
            "--db",
            path_text(&db),
            "--config",
            path_text(&config),
            "--source-id",
            source_id,
        ],
    );
    assert!(granted.contains("Approved"), "{granted}");
    let grants_after: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(grants_after, 1);
    let revoked = cli_ok(
        &scratch.0,
        &[
            "content",
            "revoke",
            "--db",
            path_text(&db),
            "--source-id",
            source_id,
        ],
    );
    assert!(revoked.contains("revoked"), "{revoked}");
    let grants_revoked: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(grants_revoked, 0);
}

#[test]
fn artifact_replay_correction_and_content_grant_revocation_are_idempotent_and_deny() {
    let source = ExtensionId::parse("harness.fixture.er12-store").unwrap();
    let identity = |operation_id: Option<&str>| ObservationIdentity {
        scope: ObservationScope::Session,
        session_id: Some("session-er12-store".into()),
        worker_id: Some("worker-blue".into()),
        turn_id: Some("turn-er12-store".into()),
        operation_id: operation_id.map(str::to_owned),
    };
    let check = Observation {
        harness_id: source.clone(),
        event_id: "check-er12-pass".into(),
        revision: 0,
        identity: identity(Some("op-check-er12")),
        observed_at_unix_ns: 200,
        kind: ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    };
    let artifact = |revision: u32, byte: char| Observation {
        harness_id: source.clone(),
        event_id: "artifact-er12".into(),
        revision,
        identity: identity(None),
        observed_at_unix_ns: 100,
        kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(format!(
                "sha256:{}",
                byte.to_string().repeat(64)
            )),
            origin: ArtifactOrigin::ProducerDeclared,
            linked_fact: Some(ArtifactRevisionLink {
                event_id: "check-er12-pass".into(),
                revision: 0,
                operation_id: Some("op-check-er12".into()),
            }),
        }),
    };

    let mut store = Store::open(":memory:").unwrap();
    let rows = vec![check.clone(), artifact(0, 'a')];
    let first = store
        .commit(source.as_str(), None, "cursor-er12-1", &rows)
        .unwrap();
    assert_eq!(first.inserted, 2);
    assert!(!first.replay);
    let replay = store
        .commit(source.as_str(), None, "cursor-er12-1", &rows)
        .unwrap();
    assert_eq!(replay.inserted, 0);
    assert!(replay.replay);
    let correction = store
        .commit(
            source.as_str(),
            Some("cursor-er12-1"),
            "cursor-er12-2",
            &[artifact(1, 'b')],
        )
        .unwrap();
    assert_eq!(correction.inserted, 1);
    assert!(!correction.replay);
    let correction_replay = store
        .commit(
            source.as_str(),
            Some("cursor-er12-1"),
            "cursor-er12-2",
            &[artifact(1, 'b')],
        )
        .unwrap();
    assert_eq!(correction_replay.inserted, 0);
    assert!(correction_replay.replay);
    let page = store
        .query_observations(&ObservationQuery::latest(10))
        .unwrap();
    assert_eq!(page.observations.len(), 3);
    let projection = project_artifact_revisions(&page.observations, Some(page.snapshot_id));
    assert_eq!(projection.artifact_revisions.len(), 1);
    assert_eq!(projection.links.len(), 1);
    assert_eq!(projection.links[0].basis, EvidenceBasis::Recorded);
    assert_eq!(
        projection.links[0]
            .exact_recorded_artifact()
            .unwrap()
            .known_revision()
            .unwrap()
            .as_str(),
        format!("sha256:{}", "b".repeat(64))
    );
    let mut invalid = artifact(2, 'c');
    let ObservationKind::ArtifactRevision(payload) = &mut invalid.kind else {
        unreachable!()
    };
    payload.artifact_kind = "../private".into();
    let error = store
        .commit(
            source.as_str(),
            Some("cursor-er12-2"),
            "cursor-er12-3",
            &[invalid],
        )
        .unwrap_err();
    assert!(!error.contains("private"));
    assert_eq!(
        store.source_cursor(source.as_str()).unwrap().as_deref(),
        Some("cursor-er12-2")
    );

    // Content grant is deny-by-default, revocable and rejects stale grants.
    let scope = ContentGrantScope::new(source.clone(), ContentKind::PiUserText, [9; 32]);
    assert!(store.current_content_grant(&scope).unwrap().is_none());
    let grant = store.grant_content(&scope).unwrap();
    assert_eq!(
        store.current_content_grant(&scope).unwrap(),
        Some(grant.clone())
    );
    assert!(store.revoke_bound_content(&scope).unwrap());
    assert!(store.current_content_grant(&scope).unwrap().is_none());
    assert!(!store.revoke_bound_content(&scope).unwrap());
    assert!(store.verify_content_grant(&scope, &grant).is_err());
}

fn fact(scope: &ExceptionScope, event: &str, operation: Option<&str>, at: u64) -> FactRef {
    FactRef {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
        operation_id: operation.map(str::to_owned),
        event_id: event.to_owned(),
        revision: 0,
        observed_at_unix_ns: Some(at),
        snapshot_id: Some(ReadSnapshot::from(7)),
    }
}

fn summary(scope: &ExceptionScope, at: u64) -> WorkSummary {
    WorkSummary {
        contract_version: WORK_SUMMARY_CONTRACT_VERSION,
        scope: WorkSummaryScope {
            source_session: SourceSessionKey {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone().unwrap_or_default(),
            },
            turn_worker: (scope.worker_id.is_some() || scope.turn_id.is_some()).then(|| {
                TurnWorkerKey {
                    worker_id: scope.worker_id.clone(),
                    turn_id: scope.turn_id.clone(),
                }
            }),
            snapshot_id: Some(ReadSnapshot::from(7)),
        },
        task: SummaryValue::Unknown,
        source_session: SourceSessionSummary {
            recorded_state: SummaryValue::Unknown,
            relationship: SummaryValue::Absent,
            updated_at_unix_ns: Some(at),
        },
        turn_worker: SummaryValue::Unknown,
        latest_action: SummaryValue::Unknown,
        pending_request: SummaryValue::Unknown,
        reported_changes: SummaryValue::Unknown,
        verification: SummaryValue::Unknown,
        outcome: SummaryValue::Unknown,
        usage: SummaryValue::Unknown,
        evidence_refs: Vec::new(),
        evidence_coverage: EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(1),
            snapshot_id: Some(ReadSnapshot::from(7)),
            reasons: Vec::new(),
        },
    }
}

fn er12_scope(session: &str, worker: Option<&str>, turn: &str) -> ExceptionScope {
    ExceptionScope {
        source_id: ExtensionId::parse("harness.fixture.er12").unwrap(),
        session_id: Some(session.to_owned()),
        worker_id: worker.map(str::to_owned),
        turn_id: Some(turn.to_owned()),
    }
}

#[test]
fn exception_reduction_keeps_pending_running_stale_worker_and_partial_collection_distinct() {
    let pending = er12_scope("session-pending", None, "turn-pending");
    let running = er12_scope("session-running", None, "turn-running");
    let stale = er12_scope("session-stale", None, "turn-stale");
    let worker_blue = er12_scope("session-workers", Some("worker-blue"), "turn-shared");
    let worker_amber = er12_scope("session-workers", Some("worker-amber"), "turn-shared");
    let parent = er12_scope("session-parent", None, "turn-parent");
    let child = er12_scope("session-parent", Some("worker-child"), "turn-child");

    let mut pending_summary = summary(&pending, 100);
    pending_summary.pending_request = SummaryValue::Known(PendingRequestSummary {
        kind: None,
        reason: PendingRequestReason::Approval,
        seen: Some(false),
        fact: fact(&pending, "request-pending", None, 100),
    });
    let mut running_summary = summary(&running, 120);
    running_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Running,
        reason_code: None,
        fact: fact(&running, "run-running", None, 120),
    });
    let mut stale_summary = summary(&stale, 300);
    stale_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact(&stale, "complete-stale", None, 300),
    });
    let checks = vec![
        CheckFact {
            category: "test".into(),
            result: CheckResult::Failed,
            fact: fact(&stale, "check-stale-fail", Some("op-stale"), 200),
        },
        CheckFact {
            category: "test".into(),
            result: CheckResult::Passed,
            fact: fact(&stale, "check-stale-pass", Some("op-stale"), 240),
        },
    ];
    stale_summary.verification = SummaryValue::Known(VerificationSummary {
        status: VerificationStatus::Stale,
        checks_total: SummaryValue::Known(2),
        failed_checks: SummaryValue::Known(1),
        checks,
        checks_truncated: false,
    });
    let edit = fact(&stale, "edit-stale", Some("op-edit"), 280);
    stale_summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
        records_total: SummaryValue::Known(1),
        added: SummaryValue::Unknown,
        updated: SummaryValue::Unknown,
        deleted: SummaryValue::Unknown,
        moved: SummaryValue::Unknown,
        reported_targets: SummaryValue::Known(1),
        records: vec![ReportedChangeFact {
            evidence: ChangeEvidence::ReportedTarget,
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            files: SummaryValue::Unknown,
            fact: edit,
        }],
        records_truncated: false,
    });
    let mut blue = summary(&worker_blue, 180);
    blue.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Failed,
        reason_code: Some(format!("{CANARY} raw private reason text")),
        fact: fact(&worker_blue, "worker-blue-failed", None, 180),
    });
    let mut amber = summary(&worker_amber, 190);
    amber.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact(&worker_amber, "worker-amber-complete", None, 190),
    });
    amber.verification = SummaryValue::Known(VerificationSummary {
        status: VerificationStatus::Passed,
        checks_total: SummaryValue::Known(1),
        failed_checks: SummaryValue::Known(0),
        checks: vec![CheckFact {
            category: "test".into(),
            result: CheckResult::Passed,
            fact: fact(&worker_amber, "worker-amber-pass", Some("op-amber"), 190),
        }],
        checks_truncated: false,
    });
    let mut parent_summary = summary(&parent, 400);
    parent_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact(&parent, "parent-completed", None, 400),
    });
    let mut child_summary = summary(&child, 350);
    child_summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Failed,
        reason_code: None,
        fact: fact(&child, "child-failed", None, 350),
    });
    let mut partial = summary(&er12_scope("session-partial", None, "turn-partial"), 500);
    partial.evidence_coverage.state = CoverageState::Partial;
    partial.evidence_coverage.page_truncated = true;
    partial.evidence_coverage.collection_truncated = true;
    partial.evidence_coverage.reasons = vec![CoverageReason::CollectionLimitReached];

    let partial_capture = CaptureCoverage {
        scope: CaptureScope {
            source_id: ExtensionId::parse("harness.fixture.er12").unwrap(),
            session_id: Some("session-partial".into()),
            worker_id: None,
            turn_id: None,
            snapshot_id: Some(ReadSnapshot::from(7)),
        },
        state: CaptureState::Partial,
        evidence: EvidenceCoverage {
            state: CoverageState::Partial,
            page_truncated: true,
            collection_truncated: true,
            retained_observations: Some(12),
            receipt_sequence: Some(4),
            snapshot_id: Some(ReadSnapshot::from(7)),
            reasons: vec![
                CoverageReason::EarlierObservationsOmitted,
                CoverageReason::CollectionLimitReached,
            ],
        },
        classes: vec![
            CaptureClassCoverage {
                class: CaptureClass::Checks,
                state: CaptureState::Captured,
                observed: SummaryValue::Known(2),
                expected: SummaryValue::Known(3),
                reasons: Vec::new(),
            },
            CaptureClassCoverage {
                class: CaptureClass::Commands,
                state: CaptureState::Unsupported,
                observed: SummaryValue::NotApplicable,
                expected: SummaryValue::NotApplicable,
                reasons: vec![CaptureReason::UnsupportedBySource],
            },
        ],
        classes_truncated: false,
        reasons: vec![CaptureReason::CollectorDelayed],
    };
    assert!(partial_capture.is_valid());

    let summaries = vec![
        pending_summary,
        running_summary,
        stale_summary,
        blue,
        amber,
        parent_summary,
        child_summary,
        partial,
    ];
    let reduction = reduce_exception_candidates(&summaries, &[partial_capture], false);
    assert!(
        reduction
            .candidates
            .first()
            .is_some_and(|candidate| candidate.kind == ExceptionKind::AgentRunning),
        "running agent retains first priority"
    );
    assert!(reduction.coverage.is_partial());
    assert_eq!(
        reduction
            .candidates
            .iter()
            .filter(|candidate| candidate.category == ExceptionCategory::Working)
            .count(),
        1
    );
    assert!(reduction.candidates.iter().any(|candidate| {
        candidate.kind == ExceptionKind::PendingRequest
            && candidate.category == ExceptionCategory::NeedsResponse
            && candidate.scope == pending
    }));
    assert!(reduction.candidates.iter().any(|candidate| {
        candidate.kind == ExceptionKind::AgentCompletedWithStaleCheck && candidate.scope == stale
    }));
    let failed_blue = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == worker_blue)
        .expect("failed worker candidate");
    assert_eq!(failed_blue.kind, ExceptionKind::AgentFailed);
    assert_eq!(
        failed_blue.recorded_reason,
        SummaryValue::Withheld,
        "unsafe raw reason must be withheld"
    );
    assert!(
        reduction
            .candidates
            .iter()
            .all(|candidate| !format!("{candidate:?}").contains(CANARY)),
        "candidate never carries raw reason text"
    );
    let amber_candidate = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == worker_amber)
        .expect("passing sibling worker candidate");
    assert_ne!(amber_candidate.id, failed_blue.id);
    assert!(reduction.candidates.iter().any(|candidate| {
        candidate.scope == parent && candidate.kind == ExceptionKind::AgentCompleted
    }));
    assert!(reduction.candidates.iter().any(|candidate| {
        candidate.scope == child && candidate.kind == ExceptionKind::AgentFailed
    }));
    let collection: Vec<_> = reduction
        .in_category(ExceptionCategory::CollectionAttention)
        .collect();
    assert!(
        collection
            .iter()
            .any(|candidate| candidate.kind == ExceptionKind::IncompleteSummaryCoverage)
    );
    let capture_candidate = collection
        .iter()
        .find(|candidate| candidate.kind == ExceptionKind::IncompleteCaptureCoverage)
        .expect("partial capture candidate");
    let debug = format!("{capture_candidate:?}");
    assert!(debug.contains("CollectorDelayed"));
    assert!(debug.contains("Unsupported"));
    assert!(!debug.contains(CANARY));
}

#[allow(clippy::too_many_arguments)]
fn observation(
    source: &ExtensionId,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    operation: Option<&str>,
    event: &str,
    at: u64,
    kind: ObservationKind,
) -> Observation {
    Observation {
        harness_id: source.clone(),
        event_id: event.into(),
        revision: 0,
        identity: ObservationIdentity {
            scope: ObservationScope::Session,
            session_id: Some(session.into()),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
            operation_id: operation.map(str::to_owned),
        },
        observed_at_unix_ns: at,
        kind,
    }
}

#[allow(clippy::too_many_arguments)]
fn artifact_row(
    source: &ExtensionId,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
    event: &str,
    at: u64,
    token_byte: char,
    linked_event: Option<&str>,
    linked_operation: Option<&str>,
) -> Observation {
    observation(
        source,
        session,
        worker,
        turn,
        None,
        event,
        at,
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(format!(
                "sha256:{}",
                token_byte.to_string().repeat(64)
            )),
            origin: ArtifactOrigin::ProducerDeclared,
            linked_fact: linked_event.map(|event_id| ArtifactRevisionLink {
                event_id: event_id.into(),
                revision: 0,
                operation_id: linked_operation.map(str::to_owned),
            }),
        }),
    )
}

#[test]
fn revision_verification_isolates_workers_revisions_and_acknowledgement() {
    let source = ExtensionId::parse("harness.fixture.er12-rev").unwrap();
    let session = "session-rev";
    let shared_turn = "turn-shared";
    let rows = vec![
        // Worker blue: exact same-revision pass on its own turn.
        observation(
            &source,
            session,
            Some("worker-blue"),
            Some(shared_turn),
            Some("op-blue"),
            "blue-check",
            200,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        artifact_row(
            &source,
            session,
            Some("worker-blue"),
            Some(shared_turn),
            "blue-artifact",
            100,
            'b',
            Some("blue-check"),
            Some("op-blue"),
        ),
        // Worker amber reuses the same turn ID with a different revision and fail.
        observation(
            &source,
            session,
            Some("worker-amber"),
            Some(shared_turn),
            Some("op-amber"),
            "amber-check",
            210,
            ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        ),
        artifact_row(
            &source,
            session,
            Some("worker-amber"),
            Some(shared_turn),
            "amber-artifact",
            110,
            'a',
            Some("amber-check"),
            Some("op-amber"),
        ),
        observation(
            &source,
            session,
            Some("worker-amber"),
            Some(shared_turn),
            None,
            "amber-complete",
            220,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ),
        // Parent completed while a same-session child worker failed.
        observation(
            &source,
            session,
            None,
            Some("turn-parent"),
            None,
            "parent-complete",
            400,
            ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        ),
        observation(
            &source,
            session,
            Some("worker-child"),
            Some("turn-child"),
            None,
            "child-failed",
            350,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: Some("synthetic_failure".into()),
            },
        ),
        // Stale pass before later compatible edit in its own exact scope.
        observation(
            &source,
            session,
            Some("worker-stale"),
            Some("turn-stale"),
            Some("op-stale"),
            "stale-pass",
            500,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        observation(
            &source,
            session,
            Some("worker-stale"),
            Some("turn-stale"),
            Some("op-edit"),
            "stale-edit",
            600,
            ObservationKind::FileChange(agenturm_kernel::FileChange {
                files: 1,
                digest: "a".repeat(64),
            }),
        ),
        // Wrong-revision pair: selected artifact B, check explicitly linked to A.
        artifact_row(
            &source,
            session,
            Some("worker-old"),
            Some("turn-old"),
            "old-artifact-a",
            700,
            'c',
            Some("old-check"),
            Some("op-old"),
        ),
        observation(
            &source,
            session,
            Some("worker-old"),
            Some("turn-old"),
            Some("op-old"),
            "old-check",
            710,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        artifact_row(
            &source,
            session,
            Some("worker-old"),
            Some("turn-old"),
            "new-artifact-b",
            720,
            'd',
            None,
            None,
        ),
    ];
    let reduction = reduce_revision_verification(&rows, Some(ReadSnapshot::from(7)), false);

    let blue_scope = agenturm_kernel::verification_outcome::OutcomeScopeKey {
        source_id: source.clone(),
        session_id: session.into(),
        worker_id: Some("worker-blue".into()),
        turn_id: Some(shared_turn.into()),
    };
    let amber_scope = agenturm_kernel::verification_outcome::OutcomeScopeKey {
        worker_id: Some("worker-amber".into()),
        ..blue_scope.clone()
    };
    let blue = reduction.scope(&blue_scope).expect("blue scope");
    assert_eq!(blue.verdict, RevisionVerdict::PassedForRecordedRevision);
    assert_eq!(
        blue.exact_selected_artifact
            .as_ref()
            .and_then(|artifact| artifact.known_revision())
            .map(|token| token.as_str()),
        Some(format!("sha256:{}", "b".repeat(64)).as_str())
    );
    assert!(blue.contradictions.is_empty());
    let amber = reduction.scope(&amber_scope).expect("amber scope");
    assert_eq!(amber.verdict, RevisionVerdict::FailedForRecordedRevision);
    assert!(
        amber
            .contradictions
            .iter()
            .any(|entry| entry.kind == CompletionContradictionKind::FailedCheck)
    );
    assert!(
        amber
            .checks
            .iter()
            .all(|check| check.fact.event_id != "blue-check")
    );

    let parent_scope = agenturm_kernel::verification_outcome::OutcomeScopeKey {
        source_id: source.clone(),
        session_id: session.into(),
        worker_id: None,
        turn_id: Some("turn-parent".into()),
    };
    let parent = reduction.scope(&parent_scope).expect("parent scope");
    assert_eq!(parent.verdict, RevisionVerdict::NoApplicableCheckRecorded);
    assert!(parent.contradictions.iter().any(|entry| {
        entry.kind == CompletionContradictionKind::FailedDelegatedWorker
            && entry
                .worker_scope
                .as_ref()
                .is_some_and(|scope| scope.worker_id.as_deref() == Some("worker-child"))
    }));

    let stale_scope = agenturm_kernel::verification_outcome::OutcomeScopeKey {
        source_id: source.clone(),
        session_id: session.into(),
        worker_id: Some("worker-stale".into()),
        turn_id: Some("turn-stale".into()),
    };
    let stale = reduction.scope(&stale_scope).expect("stale scope");
    assert_eq!(stale.verdict, RevisionVerdict::PassedBeforeLaterChange);
    assert_ne!(stale.verdict, RevisionVerdict::PassedForRecordedRevision);

    let old_scope = agenturm_kernel::verification_outcome::OutcomeScopeKey {
        source_id: source.clone(),
        session_id: session.into(),
        worker_id: Some("worker-old".into()),
        turn_id: Some("turn-old".into()),
    };
    let old = reduction.scope(&old_scope).expect("old scope");
    assert_eq!(old.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert!(
        old.checks
            .iter()
            .all(|check| check.verdict != agenturm_kernel::revision_verification::CheckRevisionVerdict::PassedForRecordedRevision)
    );

    // Reviewer acknowledgement never changes verification and goes stale when
    // scope, snapshot or recorded revision changes.
    let acknowledgement = ReviewerAcknowledgement::for_verification(blue);
    let applied = apply_reviewer_acknowledgement(blue, Some(&acknowledgement));
    assert_eq!(applied.acknowledgement, AcknowledgementState::Acknowledged);
    assert_eq!(applied.verification, blue.clone());
    let mut wrong_snapshot = acknowledgement.clone();
    wrong_snapshot.snapshot_id = Some(ReadSnapshot::from(99));
    let stale_ack = apply_reviewer_acknowledgement(blue, Some(&wrong_snapshot));
    assert_eq!(
        stale_ack.acknowledgement,
        AcknowledgementState::StaleAcknowledgement
    );
    assert_eq!(stale_ack.verification.verdict, blue.verdict);
    let mut wrong_artifact = acknowledgement;
    if let Some(artifact) = wrong_artifact.artifact.as_mut() {
        artifact.revision = SummaryValue::Known(
            agenturm_kernel::evidence_contracts::ArtifactRevisionToken::parse(format!(
                "sha256:{}",
                "f".repeat(64)
            ))
            .unwrap(),
        );
    }
    let stale_artifact = apply_reviewer_acknowledgement(blue, Some(&wrong_artifact));
    assert_eq!(
        stale_artifact.acknowledgement,
        AcknowledgementState::StaleAcknowledgement
    );
    assert_eq!(stale_artifact.verification, *blue);
}

#[test]
fn native_return_is_typed_truthful_and_preserves_origin_context() {
    let entry = |source: &str, session: &str, worker: Option<&str>, snapshot: u64| RequestEntry {
        owner: WorkAnchor {
            source: source.into(),
            session: session.into(),
            worker: worker.map(str::to_owned),
            turn: Some("turn-er12".into()),
        },
        event_id: "request-er12".into(),
        revision: 2,
        timestamp: 10,
        reason: "approval".into(),
        kind: None,
        command: Some("synthetic private command".into()),
        seen: false,
        proof: RequestProof {
            snapshot_id: ReadSnapshot::from(snapshot),
            history_identity: Some("history-er12".into()),
        },
    };
    let codex = WorkflowResume {
        request: entry("harness.codex.local", "session-22", None, 42),
        runtime: ResumeRuntime::Codex,
    };
    assert_eq!(codex.state().command(), Some("codex resume session-22"));
    assert_eq!(codex.unavailable_reason(), None);
    let claude = WorkflowResume {
        request: entry("harness.claude.local", "ab-09_cd", None, 42),
        runtime: ResumeRuntime::Claude,
    };
    assert_eq!(claude.state().command(), Some("claude --resume ab-09_cd"));
    let worker = WorkflowResume {
        request: entry("harness.codex.local", "session-22", Some("worker-blue"), 42),
        runtime: ResumeRuntime::Codex,
    };
    assert_eq!(worker.state().command(), None);
    assert!(worker.unavailable_reason().is_some());
    let invalid = WorkflowResume {
        request: entry("harness.codex.local", "--help", None, 42),
        runtime: ResumeRuntime::Codex,
    };
    assert_eq!(invalid.state().command(), None);
    assert!(invalid.unavailable_reason().is_some());
    assert!(!format!("{:?}", codex.state()).contains("synthetic private command"));
    assert!(
        !codex
            .state()
            .message()
            .contains("synthetic private command")
    );

    // A replaced snapshot or owner stays stale and never presents a copy fallback.
    let origin = entry("harness.codex.local", "session-22", None, 42);
    let changed_snapshot = entry("harness.codex.local", "session-22", None, 43);
    assert_eq!(
        codex.state_for(&changed_snapshot).command(),
        None,
        "stale evidence never offers a resume command"
    );
    assert_eq!(
        codex.state_for(&origin).command(),
        Some("codex resume session-22")
    );
    let other_source = entry("harness.claude.local", "session-22", None, 42);
    assert_eq!(codex.state_for(&other_source).command(), None);
}
