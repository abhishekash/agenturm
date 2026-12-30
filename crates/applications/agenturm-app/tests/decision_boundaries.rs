//! Decision-home privacy and extension compatibility boundaries (agenturm-8gr.28 / E2).
//!
//! Every case is self-contained synthetic metadata: configured fixture batches,
//! legacy archive fixture data, capability descriptors and synthetic Pi/JSONL
//! bytes written under a temporary scratch root. No real operator database,
//! provider transcript, network call, Git checkout or worktree is read.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use agenturm_app::capability_report::report_with_configured;
use agenturm_kernel::artifact_revision::{
    ArtifactRevisionCapability, ArtifactRevisionObservation, ArtifactRevisionValue,
    ObservationArtifactRevisionOrigin as ArtifactOrigin,
};
use agenturm_kernel::decision_delta::{
    DecisionCurrentState, DecisionCursorInput, DecisionDeltaReason, DecisionDeltaStatus,
    DecisionRevisions, DecisionSnapshotCoverage, compute_decision_delta,
};
use agenturm_kernel::evidence_contracts::{
    CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
};
use agenturm_kernel::exception_candidates::{ExceptionScope, reduce_exception_candidates};
use agenturm_kernel::work_summary::{
    CheckFact, CheckResult, CoverageReason, CoverageState, EvidenceCoverage, FactRef, OutcomeState,
    OutcomeSummary, SourceSessionKey, SourceSessionSummary, SummaryValue, TurnWorkerKey,
    VerificationStatus, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION, WorkSummary,
    WorkSummaryScope,
};
use agenturm_kernel::{
    Capability, ExtensionId, ExtensionPlugin, Harness, Kernel, MetricRow, Observation,
    ObservationIdentity, ObservationKind, ObservationQuery, ObservationStore, RawObservation,
    ReadIncarnation, ReadSnapshot, Snapshot,
};
use agenturm_protocol::capability_report::{
    CapabilityDimension, ProviderCapabilityDescriptor, ProviderOrigin, QualificationProvenance,
};
use agenturm_runtime::{ObservationV1Decoder, SourceBatchDecoder};
use agenturm_store::Store;
use agenturm_ui::LoadedView;
use agenturm_ui::decision_privacy::{
    AccessBinding, AccessKind, PrivacyContext, PrivacyGuidance, PrivacyNotice, SensitiveAccess,
};
use agenturm_ui::evidence_inbox::decision_home::{DecisionHomeInput, DecisionHomePresenter};
use agenturm_ui::evidence_inbox::{
    InboxAvailability, InboxCatalog, InboxNativeReturn, InboxOwner, InboxPresentation,
    InboxRouteLookup, InboxUnauthorizedReason,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const DECISION_CONFIGURED_PLUGIN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_home/configured_plugin.json"
));
const DECISION_CONFIGURED_PROVIDER_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_home/configured_provider.json"
));
const DECISION_CONFIGURED_BATCH_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_home/configured_provider_batch.json"
));
const DECISION_LEGACY_ARCHIVE_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_home/legacy_archive.json"
));
const DECISION_MANIFEST_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/decision_home/manifest.json"
));
const ARTIFACT_CONFIGURED_PLUGIN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/artifact_revision/configured_plugin.json"
));
const ARTIFACT_PRODUCER_BATCH_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/artifact_revision/producer_batch.json"
));
const PRIVACY_DOC: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../docs/privacy.md"
));

const PI_PROMPT_CANARY: &str = "boundary-pi-prompt-canary-not-for-display";
const PI_EDIT_OLD_CANARY: &str = "boundary-pi-edit-old-canary";
const PI_EDIT_NEW_CANARY: &str = "boundary-pi-edit-new-canary";

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        loop {
            let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "agenturm-decision-boundaries-{label}-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Self(fs::canonicalize(&path).expect("canonicalize scratch root"));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create scratch root: {error}"),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("synthetic scratch path is UTF-8")
}

fn run_cli(home: &Path, args: &[&str]) -> Output {
    let tmp = home.join("tmp");
    let _ = fs::create_dir_all(&tmp);
    Command::new(env!("CARGO_BIN_EXE_agenturm"))
        .args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("TMPDIR", &tmp)
        .output()
        .expect("run agenturm CLI")
}

fn run_cli_owned(home: &Path, args: &[String]) -> Output {
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    run_cli(home, &refs)
}

fn ok_stdout(label: &str, output: &Output) -> String {
    assert!(
        output.status.success(),
        "{label} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("CLI stdout is UTF-8")
}

fn assert_forbidden_absent(channel: &str, bytes: &[u8], forbidden: &[&str]) {
    let text = String::from_utf8_lossy(bytes);
    for value in forbidden {
        assert!(
            !text.contains(value),
            "{channel} leaked forbidden synthetic private text"
        );
    }
}

fn assert_output_clean(channel: &str, output: &Output, forbidden: &[&str]) {
    assert_forbidden_absent(&format!("{channel} stdout"), &output.stdout, forbidden);
    assert_forbidden_absent(&format!("{channel} stderr"), &output.stderr, forbidden);
}

// ---------------------------------------------------------------------------
// Configured synthetic plugin admission helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
struct ConfiguredDecisionPlugin {
    contract_version: u16,
    plugin_id: String,
    capability_id: String,
    source_id: String,
}

fn configured_decision_plugin() -> ConfiguredDecisionPlugin {
    let fixture: ConfiguredDecisionPlugin = serde_json::from_str(DECISION_CONFIGURED_PLUGIN_JSON)
        .expect("parse configured decision-home plugin fixture");
    assert_eq!(fixture.contract_version, 1);
    fixture
}

#[derive(Clone)]
struct BoundaryPlugin {
    plugin_id: ExtensionId,
    capability_id: ExtensionId,
    source_id: ExtensionId,
    rows: Vec<RawObservation>,
}

impl ExtensionPlugin for BoundaryPlugin {
    fn id(&self) -> ExtensionId {
        self.plugin_id.clone()
    }

    fn register(&self, kernel: &mut Kernel) -> Result<(), String> {
        kernel
            .register_harness(
                self.source_id.clone(),
                BoundaryHarness {
                    rows: self.rows.clone(),
                },
            )
            .map_err(|error| error.to_string())?;
        kernel
            .register_capability(self.capability_id.clone(), BoundaryCapability)
            .map_err(|error| error.to_string())
    }
}

struct BoundaryHarness {
    rows: Vec<RawObservation>,
}

impl Harness for BoundaryHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(self.rows.clone())
    }
}

struct BoundaryCapability;

impl Capability for BoundaryCapability {
    fn evaluate(&self, observations: &[Observation]) -> Result<Vec<MetricRow>, String> {
        Ok(vec![MetricRow {
            label: "Observations".into(),
            value: observations.len().to_string(),
        }])
    }
}

fn snapshot_from_plugin(
    plugin_id: &str,
    capability_id: &str,
    source_id: &str,
    rows: Vec<RawObservation>,
) -> Snapshot {
    let plugin = BoundaryPlugin {
        plugin_id: ExtensionId::parse(plugin_id).expect("valid synthetic plugin ID"),
        capability_id: ExtensionId::parse(capability_id).expect("valid synthetic capability ID"),
        source_id: ExtensionId::parse(source_id).expect("valid synthetic source ID"),
        rows,
    };
    let mut kernel = Kernel::new();
    let before = kernel.refresh();
    assert!(before.observations.is_empty());
    kernel
        .register_plugin(plugin)
        .expect("synthetic plugin registers through the ordinary plugin path");
    let snapshot = kernel.refresh();
    assert!(
        snapshot.failures.is_empty(),
        "synthetic plugin admission failed: {:?}",
        snapshot.failures
    );
    assert!(
        snapshot
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == source_id),
        "kernel must stamp every observation with the configured source"
    );
    snapshot
}

fn metric(snapshot: &Snapshot, capability_id: &str, label: &str) -> Option<String> {
    snapshot
        .metrics
        .get(&ExtensionId::parse(capability_id).unwrap())?
        .iter()
        .find(|row| row.label == label)
        .map(|row| row.value.clone())
}

fn configured_rows() -> Vec<RawObservation> {
    let fixture = configured_decision_plugin();
    let prepared = ObservationV1Decoder
        .decode_batch(DECISION_CONFIGURED_BATCH_JSON, &fixture.source_id)
        .expect("configured synthetic provider batch decodes through protocol admission");
    assert_eq!(prepared.observations.len(), 7);
    prepared.observations
}

fn decoded_batch(json: &str, source_id: &str, expected: usize) -> Vec<RawObservation> {
    let prepared = ObservationV1Decoder
        .decode_batch(json, source_id)
        .expect("legacy synthetic batch decodes through protocol admission");
    assert_eq!(prepared.observations.len(), expected);
    prepared.observations
}

fn commit_snapshot(db: &Path, source_id: &str, cursor: &str, snapshot: &Snapshot) {
    let rows = snapshot
        .observations
        .iter()
        .filter(|row| row.harness_id.as_str() == source_id)
        .cloned()
        .collect::<Vec<_>>();
    assert!(!rows.is_empty());
    let mut store = Store::open(db).expect("open synthetic durable store");
    let committed = store
        .commit(source_id, None, cursor, &rows)
        .expect("commit synthetic observations");
    assert_eq!(committed.inserted, rows.len());
    assert!(!committed.replay);
}

fn configured_store(scratch: &Scratch) -> (ConfiguredDecisionPlugin, Snapshot, PathBuf) {
    let fixture = configured_decision_plugin();
    let snapshot = snapshot_from_plugin(
        &fixture.plugin_id,
        &fixture.capability_id,
        &fixture.source_id,
        configured_rows(),
    );
    let db = scratch.path().join("history.sqlite");
    commit_snapshot(&db, &fixture.source_id, "configured-cursor-1", &snapshot);
    (fixture, snapshot, db)
}

// ---------------------------------------------------------------------------
// Legacy archive fixture helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
struct LegacyArchiveFixture {
    contract_version: u16,
    format: LegacyArchiveFormat,
    source_id: String,
    expected_legacy_owner: LegacyOwner,
    legacy_work_summary: Value,
    legacy_observation_batch: Value,
    private_canary_probe: PrivateCanaryProbe,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacyArchiveFormat {
    kind: String,
    schema_version: u32,
    archive_version: u32,
    preserved: bool,
    upgraded_in_place: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct LegacyOwner {
    source_id: String,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct PrivateCanaryProbe {
    marker: String,
    canary_value: String,
    never_project: bool,
}

fn legacy_archive() -> LegacyArchiveFixture {
    let fixture: LegacyArchiveFixture =
        serde_json::from_str(DECISION_LEGACY_ARCHIVE_JSON).expect("parse legacy archive fixture");
    assert_eq!(fixture.contract_version, 1);
    assert_eq!(fixture.format.kind, "legacy-history");
    assert_eq!(fixture.format.schema_version, 35);
    assert_eq!(fixture.format.archive_version, 1);
    assert!(fixture.format.preserved);
    assert!(!fixture.format.upgraded_in_place);
    assert!(fixture.private_canary_probe.never_project);
    fixture
}

fn manifest_canary_marker() -> String {
    let manifest: Value = serde_json::from_str(DECISION_MANIFEST_JSON).expect("parse manifest");
    manifest["canary"]["marker"]
        .as_str()
        .expect("manifest canary marker")
        .to_owned()
}

// ---------------------------------------------------------------------------
// Decision summary / UI boundary helpers
// ---------------------------------------------------------------------------

fn exact_scope(source: &str, session: &str, worker: Option<&str>, turn: &str) -> ExceptionScope {
    ExceptionScope {
        source_id: ExtensionId::parse(source).expect("valid source ID"),
        session_id: Some(session.to_owned()),
        worker_id: worker.map(str::to_owned),
        turn_id: Some(turn.to_owned()),
    }
}

fn fact_for(
    scope: &ExceptionScope,
    event_id: &str,
    operation_id: Option<&str>,
    at: u64,
) -> FactRef {
    FactRef {
        source_id: scope.source_id.clone(),
        session_id: scope.session_id.clone(),
        worker_id: scope.worker_id.clone(),
        turn_id: scope.turn_id.clone(),
        operation_id: operation_id.map(str::to_owned),
        event_id: event_id.to_owned(),
        revision: 0,
        observed_at_unix_ns: Some(at),
        snapshot_id: Some(ReadSnapshot::from(7)),
    }
}

fn base_summary(scope: &ExceptionScope, at: u64) -> WorkSummary {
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

fn summary_with_check(
    scope: &ExceptionScope,
    at: u64,
    result: CheckResult,
    event_id: &str,
    operation_id: &str,
) -> WorkSummary {
    let mut summary = base_summary(scope, at);
    summary.verification = SummaryValue::Known(VerificationSummary {
        status: if result == CheckResult::Failed {
            VerificationStatus::Failed
        } else {
            VerificationStatus::Passed
        },
        checks_total: SummaryValue::Known(1),
        failed_checks: SummaryValue::Known(u64::from(result == CheckResult::Failed)),
        checks: vec![CheckFact {
            category: "test".into(),
            result,
            fact: fact_for(scope, event_id, Some(operation_id), at),
        }],
        checks_truncated: false,
    });
    summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Completed,
        reason_code: None,
        fact: fact_for(scope, &format!("{event_id}-complete"), None, at + 1),
    });
    summary
}

fn summary_failed_with_raw_reason(scope: &ExceptionScope, at: u64, reason: &str) -> WorkSummary {
    let mut summary = base_summary(scope, at);
    summary.outcome = SummaryValue::Known(OutcomeSummary {
        state: OutcomeState::Failed,
        reason_code: Some(reason.to_owned()),
        fact: fact_for(scope, "failed-reason-event", None, at),
    });
    summary
}

fn permission_denied_capture(source: &str, session: &str) -> CaptureCoverage {
    let coverage = CaptureCoverage {
        scope: CaptureScope {
            source_id: ExtensionId::parse(source).expect("valid source ID"),
            session_id: Some(session.to_owned()),
            worker_id: None,
            turn_id: None,
            snapshot_id: Some(ReadSnapshot::from(7)),
        },
        state: CaptureState::Partial,
        evidence: EvidenceCoverage {
            state: CoverageState::Partial,
            page_truncated: true,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(1),
            snapshot_id: Some(ReadSnapshot::from(7)),
            reasons: vec![CoverageReason::EarlierObservationsOmitted],
        },
        classes: Vec::new(),
        classes_truncated: false,
        reasons: vec![CaptureReason::PermissionDenied],
    };
    assert!(coverage.is_valid());
    coverage
}

fn guidance_text(guidance: PrivacyGuidance) -> String {
    let mut text = format!(
        "{} {} {} {}",
        guidance.title, guidance.strip, guidance.context_note, guidance.footer
    );
    for section in guidance.sections {
        text.push(' ');
        text.push_str(section.heading);
        for line in section.lines {
            text.push(' ');
            text.push_str(line);
        }
    }
    text
}

fn canary_binding(marker: &str) -> AccessBinding {
    AccessBinding {
        source_id: Some(format!("{marker}-SOURCE")),
        session_id: Some(format!("{marker}-SESSION")),
        worker_id: Some(format!("{marker}-WORKER")),
        turn_id: Some(format!("{marker}-TURN")),
        operation_id: Some(format!("{marker}-OPERATION")),
        event_id: Some(format!("{marker}-EVENT")),
        capability: Some(format!("{marker}-CAPABILITY")),
        target: Some(format!("{marker}-TARGET")),
    }
}

fn binding_values(binding: &AccessBinding) -> Vec<String> {
    [
        &binding.source_id,
        &binding.session_id,
        &binding.worker_id,
        &binding.turn_id,
        &binding.operation_id,
        &binding.event_id,
        &binding.capability,
        &binding.target,
    ]
    .into_iter()
    .flatten()
    .cloned()
    .collect()
}

// ---------------------------------------------------------------------------
// Pi native content proof helpers
// ---------------------------------------------------------------------------

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn timestamp_ns(rfc3339: &str) -> u64 {
    let parsed = OffsetDateTime::parse(rfc3339, &Rfc3339).expect("synthetic timestamp");
    u64::try_from(parsed.unix_timestamp_nanos()).expect("positive timestamp")
}

fn pi_file_proof(path: &Path) -> (String, String) {
    let bytes = fs::read(path).expect("read synthetic Pi transcript");
    let metadata = fs::metadata(path).expect("stat synthetic Pi transcript");
    let header_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |index| index + 1);
    let header_digest = sha256_hex(&bytes[..header_end]);
    let generation =
        sha256_hex(format!("{}:{}:{header_digest}", metadata.dev(), metadata.ino()).as_bytes());
    let cursor = format!(
        "v2:{}:{}:{}:{}:{header_digest}:{generation}:fixture",
        metadata.dev(),
        metadata.ino(),
        bytes.len(),
        sha256_hex(&bytes)
    );
    (cursor, generation)
}

struct PiBoundaryFixture {
    config: PathBuf,
    db: PathBuf,
    source_file: PathBuf,
    prompt_event_id: String,
    edit_event_id: String,
}

fn write_pi_boundary_fixture(scratch: &Scratch) -> PiBoundaryFixture {
    let root = scratch.path();
    let source_file = root.join("pi-boundary.jsonl");
    let prompt_row = json!({
        "type": "message",
        "id": "turn-user",
        "timestamp": "2026-11-20T12:00:00Z",
        "message": {
            "role": "user",
            "content": PI_PROMPT_CANARY,
        },
    });
    let edit_args = json!({
        "path": "src/boundary.rs",
        "oldText": PI_EDIT_OLD_CANARY,
        "newText": PI_EDIT_NEW_CANARY,
    });
    let assistant_row = json!({
        "type": "message",
        "id": "assistant-row",
        "timestamp": "2026-11-20T12:00:01Z",
        "message": {
            "role": "assistant",
            "content": [{
                "type": "toolCall",
                "id": "call_1",
                "name": "edit",
                "arguments": edit_args,
            }],
        },
    });
    let source_text = format!(
        "{}\n{}\n{}\n",
        json!({"type": "session", "id": "pi-boundary-session"}),
        prompt_row,
        assistant_row
    );
    fs::write(&source_file, source_text).expect("write synthetic Pi transcript");
    let (cursor, generation) = pi_file_proof(&source_file);

    let adapter = root.join("fixture-adapter");
    fs::write(&adapter, b"synthetic adapter artifact\n").expect("write synthetic adapter");
    let adapter_digest = sha256_hex(&fs::read(&adapter).expect("read synthetic adapter"));
    let catalog = root.join("catalog.json");
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "version": 1,
            "plugins": [{
                "plugin_id": "example.rust-pi-harness",
                "adapter": adapter,
                "sha256": adapter_digest,
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"],
                "observation_format": "agenturm-observations/1",
            }],
        }))
        .expect("encode catalog"),
    )
    .expect("write catalog");
    let config = root.join("content-config.json");
    fs::write(
        &config,
        serde_json::to_vec(&json!({
            "version": 2,
            "plugin_host": root.join("plugin-host"),
            "plugin_catalog": catalog,
            "sources": [{
                "plugin_id": "example.rust-pi-harness",
                "source_root": source_file,
                "source_id": "harness.pi",
            }],
        }))
        .expect("encode content config"),
    )
    .expect("write content config");

    let db = root.join("content-history.sqlite");
    let summary = agenturm_kernel::pi_file_change("edit", Some(&edit_args))
        .expect("synthetic Pi edit summary");
    let mut user_identity = ObservationIdentity::session("pi-boundary-session");
    user_identity.turn_id = Some("turn-user".into());
    let mut edit_identity = ObservationIdentity::session("pi-boundary-session");
    edit_identity.turn_id = Some("turn-user".into());
    edit_identity.operation_id = Some("call_1".into());
    let user_row = Observation {
        harness_id: ExtensionId::parse("harness.pi").unwrap(),
        event_id: format!("pi:{generation}:turn-user:message"),
        revision: 0,
        identity: user_identity,
        observed_at_unix_ns: timestamp_ns("2026-11-20T12:00:00Z"),
        kind: ObservationKind::Message {
            role: "user".into(),
        },
    };
    let edit_row = Observation {
        harness_id: ExtensionId::parse("harness.pi").unwrap(),
        event_id: format!("pi:{generation}:assistant-row:file-change-0"),
        revision: 0,
        identity: edit_identity,
        observed_at_unix_ns: timestamp_ns("2026-11-20T12:00:01Z"),
        kind: ObservationKind::FileChange(summary),
    };
    {
        let mut store = Store::open_collector(&db).expect("open synthetic Pi history");
        let committed = store
            .commit("harness.pi", None, &cursor, &[user_row, edit_row])
            .expect("commit synthetic Pi observations");
        assert_eq!(committed.inserted, 2);
    }
    PiBoundaryFixture {
        config,
        db,
        source_file,
        prompt_event_id: format!("pi:{generation}:turn-user:message"),
        edit_event_id: format!("pi:{generation}:assistant-row:file-change-0"),
    }
}

fn enabled_content_grants(db: &Path) -> i64 {
    rusqlite::Connection::open(db)
        .expect("open synthetic content history for grant count")
        .query_row(
            "SELECT COUNT(*) FROM agenturm_content_grants WHERE enabled = 1",
            [],
            |row| row.get(0),
        )
        .expect("count enabled content grants")
}

fn content_command(
    home: &Path,
    fixture: &PiBoundaryFixture,
    action: &str,
    extra: &[&str],
) -> Output {
    let mut args = vec![
        "content".to_owned(),
        action.to_owned(),
        "--db".to_owned(),
        path_text(&fixture.db).to_owned(),
        "--source-id".to_owned(),
        "harness.pi".to_owned(),
    ];
    if action != "revoke" {
        args.extend(["--config".to_owned(), path_text(&fixture.config).to_owned()]);
    }
    args.extend(extra.iter().map(|value| (*value).to_owned()));
    run_cli_owned(home, &args)
}

fn tool_preview_args(fixture: &PiBoundaryFixture) -> Vec<String> {
    vec![
        "--kind".into(),
        "pi.edit_detail".into(),
        "--session-id".into(),
        "pi-boundary-session".into(),
        "--turn-id".into(),
        "turn-user".into(),
        "--operation-id".into(),
        "call_1".into(),
        "--event-id".into(),
        fixture.edit_event_id.clone(),
        "--revision".into(),
        "0".into(),
    ]
}

// ---------------------------------------------------------------------------
// Artificial artifact plugin (R1 replay through the integrated candidate)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
struct ConfiguredArtifactPlugin {
    contract_version: u16,
    plugin_id: String,
    capability_id: String,
    source_id: String,
}

fn artifact_fixture() -> ConfiguredArtifactPlugin {
    let fixture: ConfiguredArtifactPlugin =
        serde_json::from_str(ARTIFACT_CONFIGURED_PLUGIN_JSON).expect("parse artifact fixture");
    assert_eq!(fixture.contract_version, 1);
    fixture
}

struct ArtifactPlugin {
    plugin_id: ExtensionId,
    capability_id: ExtensionId,
    source_id: ExtensionId,
    rows: Vec<RawObservation>,
}

impl ExtensionPlugin for ArtifactPlugin {
    fn id(&self) -> ExtensionId {
        self.plugin_id.clone()
    }

    fn register(&self, kernel: &mut Kernel) -> Result<(), String> {
        kernel
            .register_harness(
                self.source_id.clone(),
                BoundaryHarness {
                    rows: self.rows.clone(),
                },
            )
            .map_err(|error| error.to_string())?;
        kernel
            .register_capability(self.capability_id.clone(), ArtifactRevisionCapability)
            .map_err(|error| error.to_string())
    }
}

fn artifact_snapshot(rows: Vec<RawObservation>) -> (ConfiguredArtifactPlugin, Snapshot) {
    let fixture = artifact_fixture();
    let plugin = ArtifactPlugin {
        plugin_id: ExtensionId::parse(&fixture.plugin_id).unwrap(),
        capability_id: ExtensionId::parse(&fixture.capability_id).unwrap(),
        source_id: ExtensionId::parse(&fixture.source_id).unwrap(),
        rows,
    };
    let mut kernel = Kernel::new();
    kernel
        .register_plugin(plugin)
        .expect("artifact synthetic plugin registers");
    let snapshot = kernel.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert!(
        snapshot
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == fixture.source_id)
    );
    (fixture, snapshot)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn configured_synthetic_plugin_registers_and_remote_capability_stays_unsupported() {
    let fixture = configured_decision_plugin();
    assert_eq!(fixture.contract_version, 1);
    assert_eq!(fixture.plugin_id, "fixture.decision-home.configured");
    assert_eq!(fixture.source_id, "harness.zeta-decision-home.configured");

    let rows = configured_rows();
    let snapshot = snapshot_from_plugin(
        &fixture.plugin_id,
        &fixture.capability_id,
        &fixture.source_id,
        rows,
    );
    assert_eq!(snapshot.observations.len(), 7);
    assert_eq!(
        metric(&snapshot, &fixture.capability_id, "Observations").as_deref(),
        Some("7")
    );
    for event_id in [
        "st-check-alpha-failed",
        "ew-request-approval",
        "pr-decision-allowed",
        "pr-decision-denied",
        "rr-check-passed",
        "rr-artifact-rev",
        "rc-lifecycle-failed",
    ] {
        assert!(
            snapshot
                .observations
                .iter()
                .any(|row| row.event_id == event_id),
            "configured batch event {event_id} was not admitted"
        );
    }

    let scratch = Scratch::new("configured");
    let db = scratch.path().join("history.sqlite");
    commit_snapshot(&db, &fixture.source_id, "configured-cursor-1", &snapshot);

    let query = run_cli(
        scratch.path(),
        &[
            "query",
            "--db",
            path_text(&db),
            "--harness-id",
            &fixture.source_id,
            "--limit",
            "50",
        ],
    );
    let query_json = ok_stdout("configured query", &query);
    let page: Value = serde_json::from_str(&query_json).expect("query JSON");
    let observations = page["observations"].as_array().expect("query observations");
    assert_eq!(observations.len(), 7);
    assert!(
        observations
            .iter()
            .all(|row| { row["harness_id"] == fixture.source_id })
    );

    let review = run_cli(
        scratch.path(),
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            &fixture.source_id,
            "--session-id",
            "session-same-title-alpha",
            "--turn-id",
            "turn-same-title-alpha",
            "--worker-id",
            "worker-alpha-1",
            "--format",
            "json",
        ],
    );
    let review_json = ok_stdout("configured review", &review);
    let receipt: Value = serde_json::from_str(&review_json).expect("review JSON");
    assert_eq!(receipt["scope"]["source_id"], fixture.source_id);
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    assert!(
        receipt["observations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["event_id"] == "st-check-alpha-failed")
    );

    // A configured provider descriptor registers beside bundled providers with
    // no provider-name branch. Its unsupported remote handoff and unknown broker
    // collection capabilities are never promoted to live qualification.
    let descriptor: ProviderCapabilityDescriptor =
        serde_json::from_str(DECISION_CONFIGURED_PROVIDER_JSON)
            .expect("parse configured provider descriptor");
    assert_eq!(descriptor.origin, ProviderOrigin::Configured);
    assert_eq!(descriptor.plugin_id, fixture.plugin_id);
    let report = report_with_configured(std::slice::from_ref(&descriptor))
        .expect("configured descriptor registers");
    assert_eq!(report.summary.providers, 6);
    assert_eq!(report.summary.live_qualified, 0);
    let provider = report
        .providers
        .iter()
        .find(|provider| provider.plugin_id == fixture.plugin_id)
        .expect("configured provider appears in report");
    assert_eq!(provider.origin, ProviderOrigin::Configured);
    assert_eq!(
        provider
            .assessment(CapabilityDimension::TerminalHandoff)
            .unwrap()
            .provenance,
        QualificationProvenance::Unsupported
    );
    assert_eq!(
        provider
            .assessment(CapabilityDimension::BrokerCollection)
            .unwrap()
            .provenance,
        QualificationProvenance::Unknown
    );
    let report_outputs = [
        report.to_json_pretty().unwrap(),
        report.render_markdown(),
        report.render_html(),
    ];
    for output in &report_outputs {
        assert!(!output.contains("\"provenance\": \"live_qualified\""));
        assert!(output.contains("unsupported"));
        assert!(output.contains("unknown"));
    }
    assert!(!DECISION_CONFIGURED_PROVIDER_JSON.contains("example.rust-"));
    assert!(!DECISION_CONFIGURED_PLUGIN_JSON.contains("example.rust-"));
}

#[test]
fn legacy_archive_is_preserved_and_old_history_stays_readable() {
    let legacy = legacy_archive();
    let manifest_marker = manifest_canary_marker();
    assert_eq!(legacy.private_canary_probe.marker, manifest_marker);
    assert!(!legacy.private_canary_probe.canary_value.is_empty());
    assert_eq!(legacy.expected_legacy_owner.source_id, legacy.source_id);
    assert_eq!(
        legacy.expected_legacy_owner.session_id,
        "session-legacy-archive"
    );
    assert_eq!(
        legacy.expected_legacy_owner.turn_id.as_deref(),
        Some("turn-legacy-archive")
    );
    assert_eq!(legacy.expected_legacy_owner.worker_id, None);
    assert_eq!(legacy.expected_legacy_owner.operation_id, None);

    let summary: WorkSummary = serde_json::from_value(legacy.legacy_work_summary.clone())
        .expect("legacy WorkSummary remains readable");
    assert_eq!(summary.contract_version, WORK_SUMMARY_CONTRACT_VERSION);
    assert_eq!(
        summary.scope.source_session.source_id.as_str(),
        legacy.source_id
    );
    assert_eq!(
        summary.scope.source_session.session_id,
        "session-legacy-archive"
    );
    assert_eq!(
        summary
            .scope
            .turn_worker
            .as_ref()
            .and_then(|scope| scope.turn_id.as_deref()),
        Some("turn-legacy-archive")
    );
    assert_eq!(summary.evidence_coverage.state, CoverageState::Partial);
    assert!(summary.evidence_coverage.page_truncated);
    assert!(summary.evidence_coverage.collection_truncated);
    let reencoded = serde_json::to_value(&summary).unwrap();
    let decoded_again: WorkSummary = serde_json::from_value(reencoded).unwrap();
    assert_eq!(decoded_again, summary);

    let source_id = legacy.source_id.clone();
    let rows = decoded_batch(&legacy.legacy_observation_batch.to_string(), &source_id, 5);
    let snapshot = snapshot_from_plugin(
        "fixture.decision-home.legacy",
        "capability.decision-home.legacy",
        &source_id,
        rows,
    );
    assert_eq!(snapshot.observations.len(), 5);

    let scratch = Scratch::new("legacy");
    let db = scratch.path().join("legacy-history.sqlite");
    commit_snapshot(&db, &source_id, "legacy-cursor-1", &snapshot);
    {
        let store = Store::open_read_only(&db).expect("reopen legacy history read-only");
        let page = store
            .query_observations(&ObservationQuery::latest(10))
            .expect("query legacy history");
        assert_eq!(page.observations.len(), 5);
        assert!(
            page.observations
                .iter()
                .all(|row| row.harness_id.as_str() == source_id)
        );
        assert!(page.observations.iter().any(|row| {
            row.event_id == "legacy-check-1"
                && row.revision == 1
                && matches!(
                    &row.kind,
                    ObservationKind::Check { category, result }
                        if category == "test" && result == "passed"
                )
        }));
        assert!(page.observations.iter().any(|row| {
            row.event_id == "legacy-lifecycle-1"
                && matches!(&row.kind, ObservationKind::Lifecycle { state, .. } if state == "completed")
        }));
    }

    let forbidden = [
        legacy.private_canary_probe.canary_value.as_str(),
        legacy.private_canary_probe.marker.as_str(),
    ];
    let query = run_cli(
        scratch.path(),
        &[
            "query",
            "--db",
            path_text(&db),
            "--harness-id",
            &source_id,
            "--session-id",
            "session-legacy-archive",
        ],
    );
    let query_json = ok_stdout("legacy query", &query);
    assert_output_clean("legacy query", &query, &forbidden);
    let page: Value = serde_json::from_str(&query_json).unwrap();
    assert_eq!(page["observations"].as_array().unwrap().len(), 5);

    let review = run_cli(
        scratch.path(),
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            &source_id,
            "--session-id",
            "session-legacy-archive",
            "--turn-id",
            "turn-legacy-archive",
            "--format",
            "json",
        ],
    );
    let review_json = ok_stdout("legacy review", &review);
    assert_output_clean("legacy review", &review, &forbidden);
    let receipt: Value = serde_json::from_str(&review_json).unwrap();
    assert_eq!(receipt["scope"]["source_id"], source_id);
    assert_eq!(receipt["scope"]["session_id"], "session-legacy-archive");
    assert_eq!(receipt["observations"].as_array().unwrap().len(), 5);
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );

    let export_dir = scratch.path().join("legacy-export");
    let exported = run_cli(
        scratch.path(),
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            &source_id,
            "--session-id",
            "session-legacy-archive",
            "--turn-id",
            "turn-legacy-archive",
            "--format",
            "html",
            "--output",
            path_text(&export_dir),
        ],
    );
    assert!(
        exported.status.success(),
        "legacy export failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    assert_output_clean("legacy export", &exported, &forbidden);
    for name in ["review.json", "review.md", "review.html"] {
        let text = fs::read_to_string(export_dir.join(name)).expect("read legacy export file");
        assert_forbidden_absent(
            &format!("legacy export {name}"),
            text.as_bytes(),
            &forbidden,
        );
    }
}

#[test]
fn cross_source_reused_ids_never_join_by_session_worker_turn_or_operation() {
    let fixture = configured_decision_plugin();
    let source_a = fixture.source_id.clone();
    let source_b = "harness.beta-decision-home.synthetic".to_owned();
    let session = "session-same-title-alpha";
    let worker = "worker-alpha-1";
    let turn = "turn-same-title-alpha";
    let operation = "op-same-title-alpha";

    let snapshot_a = snapshot_from_plugin(
        &fixture.plugin_id,
        &fixture.capability_id,
        &source_a,
        configured_rows(),
    );
    let mut identity_b = ObservationIdentity::session(session);
    identity_b.worker_id = Some(worker.into());
    identity_b.turn_id = Some(turn.into());
    identity_b.operation_id = Some(operation.into());
    let row_b = RawObservation {
        event_id: "st-check-beta-passed".into(),
        revision: 0,
        identity: identity_b,
        observed_at_unix_ns: 1_798_621_320_000_000_000,
        kind: ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    };
    let snapshot_b = snapshot_from_plugin(
        "fixture.boundary.secondary",
        "capability.boundary.secondary",
        &source_b,
        vec![row_b],
    );

    let scratch = Scratch::new("cross-source");
    let db = scratch.path().join("history.sqlite");
    commit_snapshot(&db, &source_a, "cursor-a", &snapshot_a);
    commit_snapshot(&db, &source_b, "cursor-b", &snapshot_b);

    let query_source = |source: &str| {
        let output = run_cli(
            scratch.path(),
            &[
                "query",
                "--db",
                path_text(&db),
                "--harness-id",
                source,
                "--session-id",
                session,
            ],
        );
        let text = ok_stdout("cross-source query", &output);
        let page: Value = serde_json::from_str(&text).unwrap();
        let rows = page["observations"].as_array().unwrap().clone();
        (rows, text)
    };
    let (rows_a, text_a) = query_source(&source_a);
    assert!(rows_a.iter().all(|row| row["harness_id"] == source_a));
    assert!(
        rows_a
            .iter()
            .any(|row| row["event_id"] == "st-check-alpha-failed")
    );
    assert!(!text_a.contains("st-check-beta-passed"));
    let (rows_b, text_b) = query_source(&source_b);
    assert_eq!(rows_b.len(), 1);
    assert_eq!(rows_b[0]["harness_id"], source_b);
    assert_eq!(rows_b[0]["event_id"], "st-check-beta-passed");
    assert!(!text_b.contains("st-check-alpha-failed"));

    let review_source = |source: &str| {
        let output = run_cli(
            scratch.path(),
            &[
                "review",
                "--db",
                path_text(&db),
                "--harness-id",
                source,
                "--session-id",
                session,
                "--turn-id",
                turn,
                "--worker-id",
                worker,
                "--format",
                "json",
            ],
        );
        let text = ok_stdout("cross-source review", &output);
        (text.clone(), serde_json::from_str::<Value>(&text).unwrap())
    };
    let (text_a, receipt_a) = review_source(&source_a);
    assert_eq!(receipt_a["scope"]["source_id"], source_a);
    assert!(
        receipt_a["observations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["harness_id"] == source_a)
    );
    assert!(!text_a.contains("st-check-beta-passed"));
    let (text_b, receipt_b) = review_source(&source_b);
    assert_eq!(receipt_b["scope"]["source_id"], source_b);
    assert_eq!(receipt_b["observations"].as_array().unwrap().len(), 1);
    assert!(!text_b.contains("st-check-alpha-failed"));

    // Exact owner identity keeps same-title, same-session, same-worker runs
    // distinct by source in the ordinary Decision Home presenter.
    let scope_a = exact_scope(&source_a, session, Some(worker), turn);
    let scope_b = exact_scope(&source_b, session, Some(worker), turn);
    let summaries = vec![
        summary_with_check(
            &scope_a,
            1_798_621_320_000_000_000,
            CheckResult::Failed,
            "st-check-alpha-failed",
            operation,
        ),
        summary_with_check(
            &scope_b,
            1_798_621_320_000_000_000,
            CheckResult::Passed,
            "st-check-beta-passed",
            operation,
        ),
    ];
    let reduction = reduce_exception_candidates(&summaries, &[], false);
    let candidate_a = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == scope_a)
        .expect("source A candidate");
    let candidate_b = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == scope_b)
        .expect("source B candidate");
    assert_ne!(candidate_a.id, candidate_b.id);
    assert_eq!(candidate_a.kind.category(), candidate_b.kind.category());

    let mut catalog = InboxCatalog::default();
    catalog.insert_owner(
        &source_a,
        session,
        Some(worker),
        InboxOwner::new(
            "Shared title A",
            Some("Project A"),
            "Runtime A",
            Some("Blue A"),
        ),
    );
    catalog.insert_owner(
        &source_b,
        session,
        Some(worker),
        InboxOwner::new(
            "Shared title B",
            Some("Project B"),
            "Runtime B",
            Some("Blue B"),
        ),
    );
    let routes = InboxRouteLookup::default();
    let input =
        DecisionHomeInput::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    let presenter = DecisionHomePresenter::new(input);
    assert_eq!(presenter.view().rows().len(), 2);
    let queue_items = presenter.navigation().queue().items().collect::<Vec<_>>();
    let item_a = queue_items
        .iter()
        .find(|item| item.scope == scope_a)
        .expect("source A queue item");
    let item_b = queue_items
        .iter()
        .find(|item| item.scope == scope_b)
        .expect("source B queue item");
    assert_eq!(item_a.task, "Shared title A");
    assert_eq!(item_b.task, "Shared title B");
    assert_eq!(item_a.owner, "Project A · Runtime A · Blue A");
    assert_eq!(item_b.owner, "Project B · Runtime B · Blue B");
    assert_ne!(item_a.id, item_b.id);
    let row_a = presenter
        .view()
        .rows()
        .iter()
        .find(|row| row.scope == scope_a)
        .expect("source A home row");
    let row_b = presenter
        .view()
        .rows()
        .iter()
        .find(|row| row.scope == scope_b)
        .expect("source B home row");
    assert_eq!(row_a.owner_key.source_id, source_a);
    assert_eq!(row_b.owner_key.source_id, source_b);
    assert_eq!(row_a.owner_key.session_id, row_b.owner_key.session_id);
    assert_eq!(row_a.owner_key.worker_id, row_b.owner_key.worker_id);
}

#[test]
fn restricted_permissions_withhold_raw_cause_and_unsupported_remote_routes() {
    let fixture = configured_decision_plugin();
    let source = fixture.source_id.clone();
    let session = "session-restricted-boundary";
    let raw_reason = "BOUNDARY_RAW_CAUSE_CANARY must not be disclosed";
    let worker_scope = exact_scope(
        &source,
        session,
        Some("worker-restricted"),
        "turn-restricted",
    );
    let pending_scope = exact_scope(&source, session, Some("worker-pending"), "turn-pending");
    let failed_summary = summary_failed_with_raw_reason(&worker_scope, 100, raw_reason);
    let capture = permission_denied_capture(&source, session);

    let mut pending = base_summary(&pending_scope, 90);
    pending.pending_request =
        SummaryValue::Known(agenturm_kernel::work_summary::PendingRequestSummary {
            kind: None,
            reason: agenturm_kernel::work_summary::PendingRequestReason::Approval,
            seen: Some(false),
            fact: fact_for(&pending_scope, "pending-request", None, 90),
        });

    let reduction = reduce_exception_candidates(&[failed_summary, pending], &[capture], false);
    let failed = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == worker_scope)
        .expect("failed candidate");
    assert_eq!(failed.recorded_reason, SummaryValue::Withheld);
    assert!(!format!("{failed:?}").contains(raw_reason));
    let pending_candidate = reduction
        .candidates
        .iter()
        .find(|candidate| candidate.scope == pending_scope)
        .expect("pending candidate");
    assert!(!format!("{pending_candidate:?}").contains(raw_reason));

    let mut catalog = InboxCatalog::default();
    catalog.insert_source(&source, "Synthetic runtime");
    catalog.insert_owner(
        &source,
        session,
        Some("worker-restricted"),
        InboxOwner::new(
            "Restricted task",
            Some("Synthetic project"),
            "Synthetic runtime",
            Some("Synthetic worker"),
        ),
    );
    catalog.insert_owner(
        &source,
        session,
        Some("worker-pending"),
        InboxOwner::new(
            "Pending task",
            Some("Synthetic project"),
            "Synthetic runtime",
            Some("Pending worker"),
        ),
    );
    let mut routes = InboxRouteLookup::default();
    routes.insert(
        &source,
        session,
        Some("worker-pending"),
        InboxNativeReturn::UnavailablePlatform {
            copy_fallback: false,
        },
    );
    routes.insert(
        &source,
        session,
        Some("worker-restricted"),
        InboxNativeReturn::UnsupportedSource,
    );

    let input =
        DecisionHomeInput::from_reduction(&reduction, &catalog, &routes, InboxAvailability::Ready);
    let presenter = DecisionHomePresenter::new(input);
    let queue_items = presenter.navigation().queue().items().collect::<Vec<_>>();
    assert!(!queue_items.is_empty());
    for item in &queue_items {
        let mut rendered = vec![
            item.task.clone(),
            item.owner.clone(),
            item.reason.clone(),
            item.latest_fact.summary.clone(),
            item.action.label.clone(),
            item.human_time.clone(),
        ];
        rendered.extend(item.notes.iter().cloned());
        rendered.extend(item.route_note.map(str::to_owned));
        let rendered = rendered.join("\n");
        assert!(!rendered.contains(raw_reason));
    }
    let pending_item = queue_items
        .iter()
        .find(|item| item.scope == pending_scope)
        .expect("pending queue item");
    assert_eq!(
        pending_item.native_return,
        InboxNativeReturn::UnavailablePlatform {
            copy_fallback: false
        }
    );
    assert!(!pending_item.action.kind.is_verified_native_return());
    assert!(!pending_item.action.kind.is_copy_only());
    assert_eq!(pending_item.action.label, "Read the request");
    assert!(
        pending_item.route_note.is_none()
            || !pending_item
                .route_note
                .as_deref()
                .unwrap()
                .contains(raw_reason)
    );

    let failed_item = queue_items
        .iter()
        .find(|item| item.scope == worker_scope)
        .expect("failed queue item");
    assert_eq!(
        failed_item.native_return,
        InboxNativeReturn::UnsupportedSource
    );
    assert!(!failed_item.action.kind.is_verified_native_return());
    assert!(!failed_item.action.kind.is_copy_only());
    assert!(!failed_item.reason.contains(raw_reason));

    let capture_item = queue_items
        .iter()
        .find(|item| {
            item.scope.session_id.as_deref() == Some(session) && item.scope.worker_id.is_none()
        })
        .expect("capture permission denied candidate");
    assert!(
        capture_item
            .notes
            .iter()
            .any(|note| note.contains("Permission denied limits capture"))
    );
    assert!(
        !capture_item
            .notes
            .iter()
            .any(|note| note.contains(raw_reason))
    );
    assert!(!format!("{:?}", presenter.view()).contains(raw_reason));
    assert!(!format!("{:?}", presenter).contains(raw_reason));

    // Unauthorized availability hides rows entirely and explains the denial.
    let unauthorized_input = DecisionHomeInput::from_reduction(
        &reduction,
        &catalog,
        &routes,
        InboxAvailability::Unauthorized {
            reason: InboxUnauthorizedReason::PermissionDenied,
        },
    );
    let unauthorized = DecisionHomePresenter::new(unauthorized_input);
    assert_eq!(
        unauthorized.presentation(),
        InboxPresentation::Unauthorized {
            reason: InboxUnauthorizedReason::PermissionDenied
        }
    );
    assert!(unauthorized.view().is_empty());
    assert!(
        unauthorized
            .view()
            .empty_message()
            .contains("Permission denied")
    );
    let unauthorized_debug = format!("{:?}", unauthorized.view());
    assert!(!unauthorized_debug.contains(raw_reason));
    assert!(!unauthorized_debug.contains("Restricted task"));

    // Configured remote capabilities remain explicitly unsupported or unknown
    // rather than being inferred as available live capability.
    let descriptor: ProviderCapabilityDescriptor =
        serde_json::from_str(DECISION_CONFIGURED_PROVIDER_JSON).unwrap();
    let report = report_with_configured(&[descriptor]).unwrap();
    let configured = report
        .providers
        .iter()
        .find(|provider| provider.plugin_id == fixture.plugin_id)
        .expect("configured provider");
    assert_eq!(
        configured
            .assessment(CapabilityDimension::TerminalHandoff)
            .unwrap()
            .provenance,
        QualificationProvenance::Unsupported
    );
    assert_eq!(
        configured
            .assessment(CapabilityDimension::BrokerCollection)
            .unwrap()
            .provenance,
        QualificationProvenance::Unknown
    );
    assert_eq!(report.summary.live_qualified, 0);
    assert!(!report.render_markdown().contains(raw_reason));
}

#[test]
fn r1_artifact_identity_replays_through_configured_plugin_store_and_review() {
    let fixture = artifact_fixture();
    assert_eq!(fixture.plugin_id, "fixture.artifact-revision");
    assert_eq!(fixture.source_id, "harness.zeta-artifact-revision");

    let prepared = ObservationV1Decoder
        .decode_batch(ARTIFACT_PRODUCER_BATCH_JSON, &fixture.source_id)
        .expect("artifact producer fixture decodes");
    let (fixture, snapshot) = artifact_snapshot(prepared.observations);
    assert_eq!(
        metric(&snapshot, &fixture.capability_id, "Artifact revisions").as_deref(),
        Some("1")
    );
    assert_eq!(
        metric(&snapshot, &fixture.capability_id, "Exact recorded links").as_deref(),
        Some("1")
    );
    assert_eq!(
        metric(&snapshot, &fixture.capability_id, "Non-exact links").as_deref(),
        Some("0")
    );

    let scratch = Scratch::new("r1-replay");
    let db = scratch.path().join("history.sqlite");
    commit_snapshot(&db, &fixture.source_id, "r1-cursor-1", &snapshot);
    let review = run_cli(
        scratch.path(),
        &[
            "review",
            "--db",
            path_text(&db),
            "--harness-id",
            &fixture.source_id,
            "--session-id",
            "session-shared-7c1e",
            "--turn-id",
            "turn-shared-9f02",
            "--worker-id",
            "worker-alpha",
            "--format",
            "json",
        ],
    );
    let text = ok_stdout("R1 replay review", &review);
    let receipt: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        receipt["revision_verification"]["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        receipt["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    let scope = &receipt["revision_verification"]["scopes"][0];
    assert_eq!(scope["scope"]["source_id"], fixture.source_id);
    assert_eq!(scope["selected_artifact"]["artifact_kind"], "workspace");
    assert_eq!(
        scope["selected_artifact"]["revision"],
        format!("sha256:{}", "a".repeat(64))
    );
    assert_eq!(
        scope["artifact_links"][0]["fact"]["event_id"],
        "check-pass-a"
    );
    assert_eq!(scope["artifact_links"][0]["link_state"], "exact");
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "passed_for_recorded_revision"
    );

    // Negative replay: an unlinked artifact and a passing check in one exact
    // scope must remain unknown rather than inheriting exact revision status.
    let identity = |operation_id: Option<&str>| {
        let mut identity = ObservationIdentity::session("session-shared-7c1e");
        identity.worker_id = Some("worker-alpha".into());
        identity.turn_id = Some("turn-shared-9f02".into());
        identity.operation_id = operation_id.map(str::to_owned);
        identity
    };
    let unlinked = vec![
        RawObservation {
            event_id: "artifact-unlinked".into(),
            revision: 0,
            identity: identity(None),
            observed_at_unix_ns: 100,
            kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "workspace".into(),
                revision: ArtifactRevisionValue::Known(format!("sha256:{}", "d".repeat(64))),
                origin: ArtifactOrigin::ProducerDeclared,
                linked_fact: None,
            }),
        },
        RawObservation {
            event_id: "check-unlinked-pass".into(),
            revision: 0,
            identity: identity(Some("op-check-unlinked")),
            observed_at_unix_ns: 200,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        },
    ];
    let (fixture_negative, negative_snapshot) = artifact_snapshot(unlinked);
    let negative_db = scratch.path().join("negative.sqlite");
    commit_snapshot(
        &negative_db,
        &fixture_negative.source_id,
        "r1-negative-cursor-1",
        &negative_snapshot,
    );
    let negative_review = run_cli(
        scratch.path(),
        &[
            "review",
            "--db",
            path_text(&negative_db),
            "--harness-id",
            &fixture_negative.source_id,
            "--session-id",
            "session-shared-7c1e",
            "--turn-id",
            "turn-shared-9f02",
            "--worker-id",
            "worker-alpha",
            "--format",
            "json",
        ],
    );
    let negative_text = ok_stdout("R1 negative replay", &negative_review);
    let negative: Value = serde_json::from_str(&negative_text).unwrap();
    assert_eq!(
        negative["revision_verification"]["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        negative["revision_verification"]["current_worktree_verified"],
        json!(false)
    );
    assert!(
        negative["revision_verification"]["scopes"][0]["artifact_links"][0]["link_state"]
            == "missing"
    );
}

#[test]
fn native_prompt_access_survives_tool_grant_revocation_and_matches_r3() {
    let scratch = Scratch::new("pi-content");
    let fixture = write_pi_boundary_fixture(&scratch);
    let prompt = [PI_PROMPT_CANARY, PI_EDIT_OLD_CANARY, PI_EDIT_NEW_CANARY];

    let listed = content_command(
        scratch.path(),
        &fixture,
        "list",
        &["--session-id", "pi-boundary-session"],
    );
    let listed_text = ok_stdout("prompt list without grant", &listed);
    assert_output_clean("prompt list", &listed, &prompt);
    let references: Value = serde_json::from_str(&listed_text).unwrap();
    let rows = references.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event_id"], fixture.prompt_event_id);
    assert_eq!(rows[0]["turn_id"], "turn-user");
    assert_eq!(enabled_content_grants(&fixture.db), 0);
    assert!(!listed_text.contains(PI_PROMPT_CANARY));

    let preview_list = content_command(
        scratch.path(),
        &fixture,
        "preview",
        &[
            "--session-id",
            "pi-boundary-session",
            "--event-id",
            &fixture.prompt_event_id,
            "--revision",
            "0",
        ],
    );
    let prompt_output = ok_stdout("prompt preview without grant", &preview_list);
    assert!(prompt_output.contains(PI_PROMPT_CANARY));
    assert!(!prompt_output.contains(PI_EDIT_OLD_CANARY));
    assert!(!prompt_output.contains(PI_EDIT_NEW_CANARY));
    assert_eq!(enabled_content_grants(&fixture.db), 0);

    let wrong_session = content_command(
        scratch.path(),
        &fixture,
        "preview",
        &[
            "--session-id",
            "other-session",
            "--event-id",
            &fixture.prompt_event_id,
            "--revision",
            "0",
        ],
    );
    assert!(!wrong_session.status.success());
    assert_output_clean("prompt preview wrong session", &wrong_session, &prompt);

    let tool_args = tool_preview_args(&fixture);
    let tool_refs = tool_args.iter().map(String::as_str).collect::<Vec<_>>();
    let denied_tool = content_command(scratch.path(), &fixture, "preview", &tool_refs);
    assert!(!denied_tool.status.success());
    assert_output_clean("tool preview without grant", &denied_tool, &prompt);
    assert!(String::from_utf8_lossy(&denied_tool.stderr).contains("requires approval"));

    let granted = content_command(
        scratch.path(),
        &fixture,
        "grant",
        &["--kind", "pi.edit_detail"],
    );
    let granted_text = ok_stdout("tool detail grant", &granted);
    assert_output_clean("tool detail grant", &granted, &prompt);
    assert!(granted_text.contains("Approved Pi file edit preview"));
    assert_eq!(enabled_content_grants(&fixture.db), 1);

    let fetched = content_command(scratch.path(), &fixture, "preview", &tool_refs);
    let fetched_text = ok_stdout("tool preview after grant", &fetched);
    assert!(fetched_text.contains("src/boundary.rs"));
    assert!(
        fetched_text.contains(PI_EDIT_OLD_CANARY) || fetched_text.contains(PI_EDIT_NEW_CANARY),
        "authorized edit preview should expose the synthetic edit detail"
    );
    assert!(!fetched_text.contains(PI_PROMPT_CANARY));

    // Revocation after fetch blocks the tool detail on the next read and does
    // not revoke grant-free native prompt access or erase retained history.
    let revoked = content_command(
        scratch.path(),
        &fixture,
        "revoke",
        &["--kind", "pi.edit_detail"],
    );
    let revoked_text = ok_stdout("tool detail revoke", &revoked);
    assert_output_clean("tool detail revoke", &revoked, &prompt);
    assert!(revoked_text.contains("revoked"));
    assert_eq!(enabled_content_grants(&fixture.db), 0);

    let revoked_tool = content_command(scratch.path(), &fixture, "preview", &tool_refs);
    assert!(!revoked_tool.status.success());
    assert_output_clean("tool preview after revoke", &revoked_tool, &prompt);
    assert!(String::from_utf8_lossy(&revoked_tool.stderr).contains("requires approval"));

    let listed_after = content_command(
        scratch.path(),
        &fixture,
        "list",
        &["--session-id", "pi-boundary-session"],
    );
    let listed_after_text = ok_stdout("prompt list after revoke", &listed_after);
    assert_output_clean("prompt list after revoke", &listed_after, &prompt);
    assert_eq!(
        serde_json::from_str::<Value>(&listed_after_text)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let preview_after = content_command(
        scratch.path(),
        &fixture,
        "preview",
        &[
            "--session-id",
            "pi-boundary-session",
            "--event-id",
            &fixture.prompt_event_id,
            "--revision",
            "0",
        ],
    );
    let preview_after_text = ok_stdout("prompt preview after revoke", &preview_after);
    assert!(preview_after_text.contains(PI_PROMPT_CANARY));
    assert_eq!(enabled_content_grants(&fixture.db), 0);
    assert!(
        fixture.source_file.is_file(),
        "revocation must not erase native logs"
    );
    let history_after_revoke = run_cli(
        scratch.path(),
        &["query", "--db", path_text(&fixture.db), "--limit", "10"],
    );
    let history_after_revoke_text = ok_stdout("history after revoke", &history_after_revoke);
    assert_output_clean("history after revoke", &history_after_revoke, &prompt);
    let history_page: Value = serde_json::from_str(&history_after_revoke_text).unwrap();
    assert_eq!(history_page["observations"].as_array().unwrap().len(), 2);

    // A source-wide revoke also blocks other content kinds without gating
    // local prompt reads.
    let regrant = content_command(
        scratch.path(),
        &fixture,
        "grant",
        &["--kind", "pi.edit_detail"],
    );
    ok_stdout("re-grant tool detail", &regrant);
    let source_revoke = content_command(scratch.path(), &fixture, "revoke", &[]);
    let source_revoke_text = ok_stdout("source revoke", &source_revoke);
    assert_output_clean("source revoke", &source_revoke, &prompt);
    assert!(source_revoke_text.contains("revoked"));
    assert_eq!(enabled_content_grants(&fixture.db), 0);
    let after_source_revoke_tool = content_command(scratch.path(), &fixture, "preview", &tool_refs);
    assert!(!after_source_revoke_tool.status.success());
    assert_output_clean(
        "tool preview after source revoke",
        &after_source_revoke_tool,
        &prompt,
    );
    let preview_after_source_revoke = content_command(
        scratch.path(),
        &fixture,
        "preview",
        &[
            "--session-id",
            "pi-boundary-session",
            "--event-id",
            &fixture.prompt_event_id,
            "--revision",
            "0",
        ],
    );
    let preview_after_source_revoke_text = ok_stdout(
        "prompt preview after source revoke",
        &preview_after_source_revoke,
    );
    assert!(preview_after_source_revoke_text.contains(PI_PROMPT_CANARY));
    assert_eq!(enabled_content_grants(&fixture.db), 0);

    // R3's closed, static guidance matches the observed native behavior and
    // never retains or renders access-binding canaries.
    let binding = canary_binding("BOUNDARY_R3_CANARY");
    let binding_values = binding_values(&binding);
    let access = SensitiveAccess {
        kind: AccessKind::Revoke,
        binding: binding.clone(),
    };
    let notice = PrivacyNotice::for_access(&access);
    assert_eq!(
        notice.context(),
        PrivacyContext::from_access(AccessKind::Revoke)
    );
    assert!(notice.strip_visible() && !notice.details_open());
    let revoke_guidance = guidance_text(notice.context().guidance());
    for expected in [
        "Native prompt reading opens without a grant or enable step and remains available after tool-content grant revocation; on Linux and macOS it is independent of tool grants.",
        "blocks tool payloads for that source, not local prompt reading, and erases neither native logs nor retained history.",
        "Prompts are bounded and terminal-sanitized, not heuristically secret-filtered; exact source, session and event checks still apply.",
    ] {
        assert!(
            revoke_guidance.contains(expected),
            "R3 guidance drifted from the observed native prompt behavior: {expected}"
        );
    }
    for canary in &binding_values {
        assert!(!revoke_guidance.contains(canary));
        assert!(!format!("{notice:?}").contains(canary));
    }
    let privacy_doc_flat = PRIVACY_DOC.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in [
        "Prompt reading does not depend on content grants, including grants explicitly revoked earlier.",
        "does not disable local prompt reading or erase native logs or stored history.",
    ] {
        assert!(privacy_doc_flat.contains(expected));
    }

    // Changing the native source after fetch invalidates the old proof and
    // yields a refusal without echoing private prompt text.
    let original = fs::read_to_string(&fixture.source_file).unwrap();
    fs::write(
        &fixture.source_file,
        original.replace(PI_PROMPT_CANARY, "changed-private-prompt"),
    )
    .unwrap();
    let changed = content_command(
        scratch.path(),
        &fixture,
        "preview",
        &[
            "--session-id",
            "pi-boundary-session",
            "--event-id",
            &fixture.prompt_event_id,
            "--revision",
            "0",
        ],
    );
    assert!(!changed.status.success());
    assert_output_clean("prompt preview after source change", &changed, &prompt);
}

#[test]
fn export_preview_refusal_and_no_overwrite_are_enforced() {
    let scratch = Scratch::new("export");
    let (fixture, _, db) = configured_store(&scratch);
    let legacy = legacy_archive();
    let forbidden = [
        legacy.private_canary_probe.canary_value.as_str(),
        legacy.private_canary_probe.marker.as_str(),
    ];

    let review_prefix = |format: &str| {
        vec![
            "review".to_owned(),
            "--db".to_owned(),
            path_text(&db).to_owned(),
            "--harness-id".to_owned(),
            fixture.source_id.clone(),
            "--session-id".to_owned(),
            "session-same-title-alpha".to_owned(),
            "--turn-id".to_owned(),
            "turn-same-title-alpha".to_owned(),
            "--worker-id".to_owned(),
            "worker-alpha-1".to_owned(),
            "--format".to_owned(),
            format.to_owned(),
        ]
    };

    let visible_entries = || {
        let mut entries = fs::read_dir(scratch.path())
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                (!name.starts_with("history.sqlite")
                    && !name.starts_with(".history.sqlite")
                    && name != "tmp")
                    .then_some(name)
            })
            .collect::<Vec<_>>();
        entries.sort();
        entries
    };
    let before_entries = visible_entries();
    for format in ["text", "json", "markdown", "html"] {
        let args = review_prefix(format);
        let output = run_cli_owned(scratch.path(), &args);
        let text = ok_stdout("review preview", &output);
        assert!(!text.is_empty(), "{format} preview should be non-empty");
        assert_output_clean("review preview", &output, &forbidden);
    }
    assert_eq!(
        before_entries,
        visible_entries(),
        "review preview without --output must not create files"
    );
    assert!(!scratch.path().join("export-new").exists());

    let export_dir = scratch.path().join("export-new");
    let mut args = review_prefix("markdown");
    args.extend(["--output".to_owned(), path_text(&export_dir).to_owned()]);
    let exported = run_cli_owned(scratch.path(), &args);
    let exported_text = ok_stdout("review export", &exported);
    assert_output_clean("review export", &exported, &forbidden);
    assert!(
        !exported_text.is_empty(),
        "export command should return the bounded receipt"
    );
    assert!(export_dir.is_dir());
    assert_eq!(
        fs::metadata(&export_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let names = ["review.json", "review.md", "review.html"];
    let mut saved = BTreeMap::new();
    for name in names {
        let path = export_dir.join(name);
        assert!(path.is_file(), "missing exported {name}");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let bytes = fs::read(&path).unwrap();
        assert_forbidden_absent(name, &bytes, &forbidden);
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(!text.is_empty());
        saved.insert(name.to_owned(), bytes);
    }
    let exported_json: Value =
        serde_json::from_slice(&saved["review.json"]).expect("exported review json");
    assert_eq!(exported_json["scope"]["source_id"], fixture.source_id);
    assert_eq!(
        exported_json["revision_verification"]["current_worktree_verified"],
        json!(false)
    );

    let collision = run_cli_owned(scratch.path(), &args);
    assert!(
        !collision.status.success(),
        "existing export must be refused"
    );
    assert_output_clean("review export collision", &collision, &forbidden);
    for name in names {
        assert_eq!(
            fs::read(export_dir.join(name)).unwrap(),
            saved[name],
            "refused export changed existing {name}"
        );
    }
    assert_eq!(
        fs::read_dir(&export_dir).unwrap().count(),
        3,
        "failed export left extra files behind"
    );

    let existing_file = scratch.path().join("existing-output");
    fs::write(&existing_file, b"keep existing bytes").unwrap();
    let mut existing_args = review_prefix("json");
    existing_args.extend(["--output".to_owned(), path_text(&existing_file).to_owned()]);
    let existing_result = run_cli_owned(scratch.path(), &existing_args);
    assert!(!existing_result.status.success());
    assert_output_clean("review export existing file", &existing_result, &forbidden);
    assert_eq!(fs::read(&existing_file).unwrap(), b"keep existing bytes");

    let missing_parent = scratch.path().join("missing-parent").join("child");
    let mut missing_args = review_prefix("json");
    missing_args.extend(["--output".to_owned(), path_text(&missing_parent).to_owned()]);
    let missing_result = run_cli_owned(scratch.path(), &missing_args);
    assert!(!missing_result.status.success());
    assert_output_clean("review export missing parent", &missing_result, &forbidden);
    assert!(!scratch.path().join("missing-parent").exists());

    let invalid_format = run_cli_owned(scratch.path(), &review_prefix("xml"));
    assert!(!invalid_format.status.success());
    assert_output_clean("review invalid format", &invalid_format, &forbidden);

    // Export privacy guidance states the preview/no-overwrite contract, and no
    // sensitive binding text is stored in the notice state.
    let export_guidance = guidance_text(PrivacyContext::Export.guidance());
    for expected in [
        "no file is written until you confirm in the export preview",
        "not redacted",
        "New files are owner-only and existing files are not overwritten.",
        "changes no settings, does not widen capture and creates or widens no grant",
    ] {
        assert!(export_guidance.contains(expected), "missing {expected}");
    }
    let binding = canary_binding("BOUNDARY_EXPORT_CANARY");
    let binding_values = binding_values(&binding);
    let access = SensitiveAccess {
        kind: AccessKind::Preview,
        binding,
    };
    let mut notice = PrivacyNotice::new(PrivacyContext::Export);
    notice.observe(&access);
    assert_eq!(
        notice.context(),
        PrivacyContext::from_access(AccessKind::Preview)
    );
    for canary in &binding_values {
        assert!(!export_guidance.contains(canary));
        assert!(!format!("{notice:?}").contains(canary));
    }
}

#[test]
fn expired_snapshots_and_decision_baselines_fail_closed_without_private_text() {
    let scratch = Scratch::new("expired");
    let db = scratch.path().join("history.sqlite");
    let source = "harness.boundary.expired";
    let source_id = ExtensionId::parse(source).unwrap();
    let mut first = ObservationIdentity::session("session-expired");
    first.turn_id = Some("turn-old".into());
    let mut second = ObservationIdentity::session("session-expired");
    second.turn_id = Some("turn-new".into());
    let old_snapshot;
    let new_snapshot;
    {
        let mut store = Store::open_collector(&db).expect("open expired-history fixture store");
        let old = Observation {
            harness_id: source_id.clone(),
            event_id: "expired-old-event".into(),
            revision: 0,
            identity: first,
            observed_at_unix_ns: 10,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        };
        let new = Observation {
            harness_id: source_id.clone(),
            event_id: "expired-new-event".into(),
            revision: 0,
            identity: second,
            observed_at_unix_ns: 100,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        };
        store
            .commit(source, None, "expired-cursor-1", &[old])
            .unwrap();
        store
            .commit(source, Some("expired-cursor-1"), "expired-cursor-2", &[new])
            .unwrap();
        let page = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap();
        old_snapshot = page.snapshot_id;
        let pruned = store.prune_observations_before(50).unwrap();
        assert_eq!(pruned.removed_observations, 1);
        let current = store
            .query_observations(&ObservationQuery::latest(10))
            .unwrap();
        assert_eq!(current.observations.len(), 1);
        assert_eq!(current.observations[0].event_id, "expired-new-event");
        new_snapshot = current.snapshot_id;
        assert!(new_snapshot.watermark() >= old_snapshot.watermark());
    }

    let legacy = legacy_archive();
    let forbidden = [
        legacy.private_canary_probe.canary_value.as_str(),
        legacy.private_canary_probe.marker.as_str(),
    ];
    let expired_query = run_cli(
        scratch.path(),
        &[
            "query",
            "--db",
            path_text(&db),
            "--snapshot-id",
            &old_snapshot.to_string(),
        ],
    );
    assert!(
        !expired_query.status.success(),
        "expired snapshot query must fail closed"
    );
    assert_output_clean("expired snapshot query", &expired_query, &forbidden);

    let fresh_query = run_cli(
        scratch.path(),
        &["query", "--db", path_text(&db), "--limit", "10"],
    );
    let fresh_text = ok_stdout("fresh query after prune", &fresh_query);
    assert_output_clean("fresh query after prune", &fresh_query, &forbidden);
    let fresh: Value = serde_json::from_str(&fresh_text).unwrap();
    assert_eq!(fresh["observations"].as_array().unwrap().len(), 1);
    assert_eq!(fresh["observations"][0]["event_id"], "expired-new-event");

    // An explicitly expired decision baseline reports partial coverage and no
    // fabricated backlog, then continues from its returned rebaseline cursor.
    let incarnation: ReadIncarnation = "01111111111111111111111111111111"
        .parse()
        .expect("synthetic incarnation");
    let current = DecisionCurrentState {
        history_identity: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        snapshot_id: ReadSnapshot::new(20, Some(incarnation)),
        coverage: DecisionSnapshotCoverage::default(),
        revisions: DecisionRevisions::default(),
    };
    let expired = compute_decision_delta(DecisionCursorInput::Expired, &current);
    assert_eq!(expired.coverage.status, DecisionDeltaStatus::CursorExpired);
    assert!(expired.coverage.is_partial());
    assert!(
        expired
            .coverage
            .has_reason(DecisionDeltaReason::CursorExpired)
    );
    assert_eq!(expired.total_count(), 0);
    assert!(expired.new_waits.is_empty());
    let rebased = expired
        .next_cursor
        .expect("expired baseline rebaseline cursor");
    assert!(rebased.is_valid());
    let continued = compute_decision_delta(DecisionCursorInput::Trusted(rebased), &current);
    assert_eq!(continued.coverage.status, DecisionDeltaStatus::Continuing);
    assert_eq!(continued.total_count(), 0);
}

#[test]
fn unauthorized_synthetic_text_never_reaches_terminal_clipboard_diagnostics_or_exports() {
    let scratch = Scratch::new("privacy");
    let db = scratch.path().join("history.sqlite");
    let configured = configured_decision_plugin();
    let configured_snapshot = snapshot_from_plugin(
        &configured.plugin_id,
        &configured.capability_id,
        &configured.source_id,
        configured_rows(),
    );
    let legacy = legacy_archive();
    let legacy_rows = decoded_batch(
        &legacy.legacy_observation_batch.to_string(),
        &legacy.source_id,
        5,
    );
    let legacy_snapshot = snapshot_from_plugin(
        "fixture.decision-home.legacy",
        "capability.decision-home.legacy",
        &legacy.source_id,
        legacy_rows,
    );
    let mut pi_identity = ObservationIdentity::session("pi-boundary-session");
    pi_identity.turn_id = Some("turn-user".into());
    let pi_snapshot = snapshot_from_plugin(
        "fixture.boundary.pi",
        "capability.boundary.pi",
        "harness.pi",
        vec![RawObservation {
            event_id: "pi:boundary-user".into(),
            revision: 0,
            identity: pi_identity,
            observed_at_unix_ns: 1_795_176_000_000_000_000,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        }],
    );
    commit_snapshot(
        &db,
        &configured.source_id,
        "privacy-configured-cursor",
        &configured_snapshot,
    );
    commit_snapshot(
        &db,
        &legacy.source_id,
        "privacy-legacy-cursor",
        &legacy_snapshot,
    );
    commit_snapshot(&db, "harness.pi", "privacy-pi-cursor", &pi_snapshot);

    // Native private prompt bytes remain on the native side; ordinary terminal,
    // clipboard, diagnostics and export paths never read or echo them.
    let native_file = scratch.path().join("pi-boundary.jsonl");
    fs::write(
        &native_file,
        format!(
            "{{\"type\":\"session\",\"id\":\"pi-boundary-session\"}}\n{{\"type\":\"message\",\"id\":\"turn-user\",\"timestamp\":\"2026-11-20T12:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"{PI_PROMPT_CANARY}\"}}}}\n"
        ),
    )
    .unwrap();
    let manifest_marker = manifest_canary_marker();
    let forbidden_values = [
        legacy.private_canary_probe.canary_value.as_str(),
        legacy.private_canary_probe.marker.as_str(),
        manifest_marker.as_str(),
        PI_PROMPT_CANARY,
        PI_EDIT_OLD_CANARY,
        PI_EDIT_NEW_CANARY,
    ];

    let db_text = path_text(&db);
    let configured_review_text = [
        "review",
        "--db",
        db_text,
        "--harness-id",
        &configured.source_id,
        "--session-id",
        "session-same-title-alpha",
        "--turn-id",
        "turn-same-title-alpha",
        "--worker-id",
        "worker-alpha-1",
        "--format",
        "text",
    ];
    let legacy_review_args = [
        "review",
        "--db",
        db_text,
        "--harness-id",
        &legacy.source_id,
        "--session-id",
        "session-legacy-archive",
        "--turn-id",
        "turn-legacy-archive",
        "--format",
        "json",
    ];
    let terminal_cases: Vec<(&str, Vec<&str>, bool)> = vec![
        (
            "query",
            vec!["query", "--db", db_text, "--limit", "100"],
            true,
        ),
        (
            "attention",
            vec!["attention", "status", "--db", db_text],
            true,
        ),
        (
            "cockpit-once-text",
            vec!["cockpit", "--once", "--db", db_text],
            true,
        ),
        (
            "cockpit-once-json",
            vec!["cockpit", "--once", "--json", "--db", db_text],
            true,
        ),
        (
            "capture-diagnostics-text",
            vec!["capture-diagnostics", "--db", db_text],
            true,
        ),
        (
            "capture-diagnostics-json",
            vec!["capture-diagnostics", "--json", "--db", db_text],
            true,
        ),
        ("doctor-text", vec!["doctor", "--db", db_text], false),
        (
            "doctor-json",
            vec!["doctor", "--json", "--db", db_text],
            false,
        ),
        (
            "review-configured-text",
            configured_review_text.to_vec(),
            true,
        ),
        ("review-legacy-json", legacy_review_args.to_vec(), true),
    ];
    for (label, args, require_success) in &terminal_cases {
        let output = run_cli(scratch.path(), args);
        if *require_success {
            assert!(
                output.status.success(),
                "{label} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert_output_clean(label, &output, &forbidden_values);
        assert_forbidden_absent(
            &format!("{label} combined"),
            &output.stdout,
            &forbidden_values,
        );
    }
    let inspected = agenturm_app::execute_inspect(&db).expect("inspect durable history");
    let inspect_text = format!("{inspected:?}");
    assert_forbidden_absent(
        "inspect snapshot",
        inspect_text.as_bytes(),
        &forbidden_values,
    );

    for format in ["text", "json", "markdown", "html"] {
        let mut args = configured_review_text.to_vec();
        args[12] = format;
        let output = run_cli(scratch.path(), &args);
        assert!(output.status.success(), "review preview {format} failed");
        assert_output_clean(
            &format!("review preview {format}"),
            &output,
            &forbidden_values,
        );
    }

    // Clipboard-bound derived text: Review receipt text (used by Review copy)
    // and the public LoadedView plain-text document (used by view copy).
    let clipboard_receipt = run_cli(scratch.path(), &configured_review_text);
    let receipt_text = ok_stdout("clipboard review text", &clipboard_receipt);
    assert_forbidden_absent(
        "clipboard review text",
        receipt_text.as_bytes(),
        &forbidden_values,
    );
    let store = Store::open_read_only(&db).unwrap();
    let mut app = agenturm_app::AgenturmApp::default_composition();
    let snapshot = app.refresh_history_query(&store, ObservationQuery::latest(500));
    let rows = snapshot
        .panes
        .values()
        .flat_map(|pane| pane.rows.clone())
        .collect::<Vec<_>>();
    let loaded = LoadedView {
        title: "Loaded view".into(),
        scope: "Loaded metadata only".into(),
        rows,
        truncated: snapshot.observations_truncated,
    };
    let clipboard_view = loaded.plain_text().expect("loaded view text");
    assert_forbidden_absent(
        "clipboard loaded view",
        clipboard_view.as_bytes(),
        &forbidden_values,
    );
    drop(store);

    // Export files from both the configured and legacy source are also clean.
    for (label, source, session, turn, dir) in [
        (
            "configured-export",
            configured.source_id.as_str(),
            "session-same-title-alpha",
            "turn-same-title-alpha",
            scratch.path().join("configured-export"),
        ),
        (
            "legacy-export",
            legacy.source_id.as_str(),
            "session-legacy-archive",
            "turn-legacy-archive",
            scratch.path().join("legacy-export"),
        ),
    ] {
        let mut args = vec![
            "review".to_owned(),
            "--db".to_owned(),
            db_text.to_owned(),
            "--harness-id".to_owned(),
            source.to_owned(),
            "--session-id".to_owned(),
            session.to_owned(),
            "--turn-id".to_owned(),
            turn.to_owned(),
            "--format".to_owned(),
            "html".to_owned(),
            "--output".to_owned(),
            path_text(&dir).to_owned(),
        ];
        if source == configured.source_id {
            args.extend(["--worker-id".to_owned(), "worker-alpha-1".to_owned()]);
        }
        let output = run_cli_owned(scratch.path(), &args);
        assert!(
            output.status.success(),
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_output_clean(label, &output, &forbidden_values);
        for name in ["review.json", "review.md", "review.html"] {
            let bytes = fs::read(dir.join(name)).unwrap();
            assert_forbidden_absent(&format!("{label} {name}"), &bytes, &forbidden_values);
        }
    }

    // Refusal and diagnostic errors never echo the canary either.
    let mut bad_review = configured_review_text.to_vec();
    bad_review[12] = "xml";
    let bad = run_cli(scratch.path(), &bad_review);
    assert!(!bad.status.success());
    assert_output_clean("review refusal", &bad, &forbidden_values);
    let bad_query = run_cli(
        scratch.path(),
        &["query", "--db", db_text, "--snapshot-id", "999999"],
    );
    if !bad_query.status.success() {
        assert_output_clean("query refusal", &bad_query, &forbidden_values);
    }

    // Privacy notice guidance/debug state has no private access binding text.
    let binding = canary_binding("BOUNDARY_CHANNEL_CANARY");
    let canaries = binding_values(&binding);
    for kind in [
        AccessKind::Grant,
        AccessKind::Deny,
        AccessKind::Revoke,
        AccessKind::Preview,
    ] {
        let notice = PrivacyNotice::for_access(&SensitiveAccess {
            kind,
            binding: binding.clone(),
        });
        let text = guidance_text(notice.context().guidance());
        for canary in &canaries {
            assert!(!text.contains(canary));
            assert!(!format!("{notice:?}").contains(canary));
        }
    }
}
