//! End-to-end artifact identity tests for the decision-home epic (agenturm-8gr.38 / R1).
//!
//! Every case travels the normal configured synthetic plugin path:
//! `ExtensionPlugin` -> `Kernel` admission -> durable `Store` -> `agenturm review`
//! receipt JSON. Inputs are self-contained synthetic metadata; these tests never
//! read Git, a checkout, a worktree path, or a provider-native transcript.

use agenturm_kernel::artifact_revision::{
    ArtifactRevisionCapability, ArtifactRevisionLink, ArtifactRevisionObservation,
    ArtifactRevisionValue, ObservationArtifactRevisionOrigin as ArtifactOrigin,
};
use agenturm_kernel::{
    ExtensionId, ExtensionPlugin, Harness, Kernel, ObservationIdentity, ObservationKind,
    ObservationStore, RawObservation, Snapshot,
};
use agenturm_runtime::{ObservationV1Decoder, SourceBatchDecoder};
use agenturm_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const CONFIGURED_PLUGIN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/artifact_revision/configured_plugin.json"
));
const PRODUCER_BATCH_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test-support/fixtures/artifact_revision/producer_batch.json"
));

// Reusable synthetic scope identities shared by the scenario builders below.
const SESSION: &str = "synthetic-artifact-session";
const TURN: &str = "synthetic-artifact-turn";
const WORKER: &str = "worker-primary";
const SIBLING: &str = "worker-sibling";

static SCRATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredPluginFixture {
    contract_version: u16,
    plugin_id: String,
    capability_id: String,
    source_id: String,
}

fn configured_fixture() -> ConfiguredPluginFixture {
    let fixture: ConfiguredPluginFixture =
        serde_json::from_str(CONFIGURED_PLUGIN_JSON).expect("parse synthetic configured plugin");
    assert_eq!(fixture.contract_version, 1);
    assert_eq!(fixture.plugin_id, "fixture.artifact-revision");
    assert_eq!(fixture.capability_id, "capability.artifact-revision");
    assert_eq!(fixture.source_id, "harness.zeta-artifact-revision");
    fixture
}

#[derive(Clone)]
struct SyntheticArtifactPlugin {
    plugin_id: ExtensionId,
    capability_id: ExtensionId,
    source_id: ExtensionId,
    rows: Vec<RawObservation>,
}

impl ExtensionPlugin for SyntheticArtifactPlugin {
    fn id(&self) -> ExtensionId {
        self.plugin_id.clone()
    }

    fn register(&self, kernel: &mut Kernel) -> Result<(), String> {
        kernel
            .register_harness(
                self.source_id.clone(),
                SyntheticArtifactHarness {
                    rows: self.rows.clone(),
                },
            )
            .map_err(|error| error.to_string())?;
        kernel
            .register_capability(self.capability_id.clone(), ArtifactRevisionCapability)
            .map_err(|error| error.to_string())
    }
}

struct SyntheticArtifactHarness {
    rows: Vec<RawObservation>,
}

impl Harness for SyntheticArtifactHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(self.rows.clone())
    }
}

fn snapshot_from_configured_plugin(
    rows: Vec<RawObservation>,
) -> (ConfiguredPluginFixture, Snapshot) {
    let fixture = configured_fixture();
    let plugin = SyntheticArtifactPlugin {
        plugin_id: ExtensionId::parse(&fixture.plugin_id).unwrap(),
        capability_id: ExtensionId::parse(&fixture.capability_id).unwrap(),
        source_id: ExtensionId::parse(&fixture.source_id).unwrap(),
        rows,
    };
    let mut kernel = Kernel::new();
    let before = kernel.refresh();
    assert!(before.observations.is_empty());
    assert!(before.metrics.is_empty());
    kernel
        .register_plugin(plugin)
        .expect("configured synthetic plugin registers through the normal path");
    let snapshot = kernel.refresh();
    (fixture, snapshot)
}

fn decoded_producer_fixture_rows() -> Vec<RawObservation> {
    let fixture = configured_fixture();
    ObservationV1Decoder
        .decode_batch(PRODUCER_BATCH_JSON, &fixture.source_id)
        .expect("existing producer fixture decodes through normal protocol admission")
        .observations
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let sequence = SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agenturm-r1-artifact-identity-{}-{sequence}",
            std::process::id()
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).expect("create isolated synthetic scratch directory");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ReceiptRun {
    receipt: Value,
    source_id: String,
    snapshot: Snapshot,
}

fn metric(snapshot: &Snapshot, capability_id: &str, label: &str) -> String {
    snapshot
        .metrics
        .get(&ExtensionId::parse(capability_id).unwrap())
        .unwrap_or_else(|| panic!("missing capability metrics for {capability_id}"))
        .iter()
        .find(|row| row.label == label)
        .map(|row| row.value.clone())
        .unwrap_or_else(|| panic!("missing metric {label}"))
}

fn review_output(
    db: &Path,
    source: &str,
    session: &str,
    turn: &str,
    worker: Option<&str>,
    format: &str,
    directory: Option<&Path>,
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agenturm"));
    command.args(["review", "--db"]).arg(db).args([
        "--harness-id",
        source,
        "--session-id",
        session,
        "--turn-id",
        turn,
        "--format",
        format,
    ]);
    if let Some(worker) = worker {
        command.args(["--worker-id", worker]);
    }
    if let Some(directory) = directory {
        command.arg("--output").arg(directory);
    }
    command.output().expect("run agenturm review")
}

fn run_receipt(
    rows: Vec<RawObservation>,
    session: &str,
    turn: &str,
    worker: Option<&str>,
) -> ReceiptRun {
    let (fixture, snapshot) = snapshot_from_configured_plugin(rows);
    assert!(
        snapshot.failures.is_empty(),
        "configured synthetic plugin failed admission: {:?}",
        snapshot.failures
    );
    assert!(
        snapshot
            .observations
            .iter()
            .all(|row| row.harness_id.as_str() == fixture.source_id),
        "kernel must stamp the configured source identity on every observation"
    );
    let metrics = snapshot
        .metrics
        .get(&ExtensionId::parse(&fixture.capability_id).unwrap())
        .cloned()
        .expect("configured artifact capability evaluates admitted rows");
    assert!(!metrics.is_empty());

    let scratch = Scratch::new();
    let db = scratch.0.join("history.sqlite");
    {
        let mut store = Store::open(&db).expect("open durable synthetic store");
        let committed = store
            .commit(
                &fixture.source_id,
                None,
                "synthetic-cursor-1",
                &snapshot.observations,
            )
            .expect("commit configured plugin observations");
        assert_eq!(committed.inserted, snapshot.observations.len());
        assert!(!committed.replay);
    }

    let output = review_output(&db, &fixture.source_id, session, turn, worker, "json", None);
    assert!(
        output.status.success(),
        "review failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: Value = serde_json::from_slice(&output.stdout).expect("parse review receipt JSON");
    ReceiptRun {
        receipt,
        source_id: fixture.source_id,
        snapshot,
    }
}

/// Run the standard synthetic scope query (SESSION / TURN / optional worker).
fn run_standard_receipt(rows: Vec<RawObservation>, worker: Option<&str>) -> ReceiptRun {
    run_receipt(rows, SESSION, TURN, worker)
}

fn revision_verification(receipt: &Value) -> &Value {
    &receipt["revision_verification"]
}

fn scoped(receipt: &Value) -> &Value {
    receipt["revision_verification"]["scopes"]
        .as_array()
        .expect("receipt has scopes")
        .first()
        .expect("exact turn receipt retains one scope")
}

fn reasons(scoped: &Value) -> Vec<&str> {
    scoped["coverage"]["reasons"]
        .as_array()
        .expect("coverage reasons array")
        .iter()
        .map(|reason| reason.as_str().expect("reason string"))
        .collect()
}

fn assert_unknown_verdict(receipt: &Value) {
    assert_eq!(
        revision_verification(receipt)["verdict"],
        "revision_or_coverage_unknown"
    );
    assert_eq!(
        revision_verification(receipt)["current_worktree_verified"],
        json!(false)
    );
    assert_ne!(
        revision_verification(receipt)["verdict"],
        "passed_for_recorded_revision"
    );
}

fn op_for(event_id: &str) -> String {
    format!("op-{event_id}")
}

fn identity(
    worker: Option<&str>,
    turn: Option<&str>,
    operation_id: Option<&str>,
) -> ObservationIdentity {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = worker.map(str::to_owned);
    identity.turn_id = turn.map(str::to_owned);
    identity.operation_id = operation_id.map(str::to_owned);
    identity
}

fn raw(
    event_id: &str,
    at: u64,
    identity: ObservationIdentity,
    kind: ObservationKind,
) -> RawObservation {
    RawObservation {
        event_id: event_id.into(),
        revision: 0,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn check_worker(event_id: &str, at: u64, result: &str, worker: Option<&str>) -> RawObservation {
    raw(
        event_id,
        at,
        identity(worker, Some(TURN), Some(&op_for(event_id))),
        ObservationKind::Check {
            category: "test".into(),
            result: result.into(),
        },
    )
}

fn check(event_id: &str, at: u64, result: &str) -> RawObservation {
    check_worker(event_id, at, result, Some(WORKER))
}

fn lifecycle_worker(event_id: &str, at: u64, state: &str, worker: Option<&str>) -> RawObservation {
    raw(
        event_id,
        at,
        identity(worker, Some(TURN), None),
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    )
}

fn lifecycle(event_id: &str, at: u64, state: &str) -> RawObservation {
    lifecycle_worker(event_id, at, state, Some(WORKER))
}

fn file_change_worker(
    event_id: &str,
    at: u64,
    files: u16,
    digest: &str,
    worker: Option<&str>,
) -> RawObservation {
    raw(
        event_id,
        at,
        identity(worker, Some(TURN), Some(&op_for(event_id))),
        ObservationKind::FileChange(agenturm_kernel::FileChange {
            files,
            digest: digest.into(),
        }),
    )
}

fn file_change(event_id: &str, at: u64, files: u16, digest: &str) -> RawObservation {
    file_change_worker(event_id, at, files, digest, Some(WORKER))
}

fn link_to_check(event_id: &str) -> ArtifactRevisionLink {
    ArtifactRevisionLink {
        event_id: event_id.into(),
        revision: 0,
        operation_id: Some(op_for(event_id)),
    }
}

fn artifact_value(
    event_id: &str,
    at: u64,
    artifact_kind: &str,
    revision: ArtifactRevisionValue,
    origin: ArtifactOrigin,
    linked_fact: Option<ArtifactRevisionLink>,
    worker: Option<&str>,
) -> RawObservation {
    raw(
        event_id,
        at,
        identity(worker, Some(TURN), None),
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: artifact_kind.into(),
            revision,
            origin,
            linked_fact,
        }),
    )
}

fn artifact_known(
    event_id: &str,
    at: u64,
    artifact_kind: &str,
    token: &str,
    origin: ArtifactOrigin,
    linked_fact: Option<ArtifactRevisionLink>,
) -> RawObservation {
    artifact_value(
        event_id,
        at,
        artifact_kind,
        ArtifactRevisionValue::Known(token.into()),
        origin,
        linked_fact,
        Some(WORKER),
    )
}

fn commit_token(byte: char) -> String {
    format!("git:{}", byte.to_string().repeat(40))
}

fn diff_token(byte: char) -> String {
    format!("diff:{}", byte.to_string().repeat(64))
}

fn workspace_token(byte: char) -> String {
    format!("sha256:{}", byte.to_string().repeat(64))
}

fn origin_label(origin: ArtifactOrigin) -> &'static str {
    match origin {
        ArtifactOrigin::ProducerDeclared => "producer_declared",
        ArtifactOrigin::AuthorizedWorkspaceCapture => "authorized_workspace_capture",
        ArtifactOrigin::Unknown => "unknown",
        ArtifactOrigin::Withheld => "withheld",
    }
}

#[test]
fn configured_plugin_fixture_reaches_exact_receipt_without_provider_branch() {
    let rows = decoded_producer_fixture_rows();
    let run = run_receipt(
        rows,
        "session-shared-7c1e",
        "turn-shared-9f02",
        Some("worker-alpha"),
    );
    assert_eq!(
        metric(
            &run.snapshot,
            "capability.artifact-revision",
            "Artifact revisions"
        ),
        "1"
    );
    assert_eq!(
        metric(
            &run.snapshot,
            "capability.artifact-revision",
            "Exact recorded links"
        ),
        "1"
    );
    assert_eq!(
        metric(
            &run.snapshot,
            "capability.artifact-revision",
            "Non-exact links"
        ),
        "0"
    );
    assert_eq!(
        metric(
            &run.snapshot,
            "capability.artifact-revision",
            "Unresolved links"
        ),
        "0"
    );

    let receipt = &run.receipt;
    assert_eq!(
        revision_verification(receipt)["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        revision_verification(receipt)["current_worktree_verified"],
        json!(false)
    );
    let scope = scoped(receipt);
    assert_eq!(scope["selected_artifact"]["artifact_kind"], "workspace");
    assert_eq!(scope["selected_artifact"]["revision"], workspace_token('a'));
    assert_eq!(scope["selected_artifact"]["origin"], "producer_declared");
    let link = &scope["artifact_links"][0];
    assert_eq!(link["fact"]["event_id"], "check-pass-a");
    assert_eq!(link["fact"]["operation_id"], "op-check-a");
    assert_eq!(link["link_state"], "exact");
    assert_eq!(link["matches_selected_artifact"], json!(true));
    assert_eq!(link["verdict"], "passed_for_recorded_revision");
    assert_eq!(link["linked_artifact"]["revision"], workspace_token('a'));

    // The admitted storage page keeps the explicit revision and link identity.
    let raw_rows = receipt["observations"].as_array().unwrap();
    assert!(raw_rows.iter().any(|row| {
        row["observation"]["kind"] == "artifact_revision"
            && row["observation"]["linked_fact"]["event_id"] == "check-pass-a"
            && row["observation"]["revision"]["value"] == workspace_token('a')
            && row["identity"]["session_id"] == "session-shared-7c1e"
            && row["identity"]["worker_id"] == "worker-alpha"
    }));

    // The configured synthetic fixture names no bundled provider.
    for bundled in ["codex", "claude", "kiro", "opencode", "pi"] {
        assert!(!CONFIGURED_PLUGIN_JSON.contains(bundled));
    }
}

#[test]
fn exact_commit_diff_and_artifact_links_are_verified_independently() {
    let cases = [
        (
            "git_commit",
            commit_token('1'),
            ArtifactOrigin::ProducerDeclared,
        ),
        ("diff", diff_token('2'), ArtifactOrigin::ProducerDeclared),
        (
            "workspace",
            workspace_token('3'),
            ArtifactOrigin::AuthorizedWorkspaceCapture,
        ),
    ];
    for (kind, token, origin) in cases {
        let rows = vec![
            artifact_known(
                "artifact-exact",
                100,
                kind,
                &token,
                origin,
                Some(link_to_check("check-test")),
            ),
            check("check-test", 200, "passed"),
            lifecycle("complete", 250, "completed"),
        ];
        let run = run_standard_receipt(rows, Some(WORKER));
        let receipt = &run.receipt;
        assert_eq!(
            revision_verification(receipt)["verdict"],
            "passed_for_recorded_revision",
            "{kind}"
        );
        assert_eq!(
            revision_verification(receipt)["current_worktree_verified"],
            json!(false)
        );
        let scope = scoped(receipt);
        assert_eq!(scope["scope"]["source_id"], run.source_id);
        assert_eq!(scope["scope"]["session_id"], SESSION);
        assert_eq!(scope["scope"]["worker_id"], WORKER);
        assert_eq!(scope["scope"]["turn_id"], TURN);
        assert_eq!(scope["selected_artifact"]["artifact_kind"], kind);
        assert_eq!(scope["selected_artifact"]["revision_state"], "known");
        assert_eq!(scope["selected_artifact"]["revision"], token);
        assert_eq!(scope["selected_artifact"]["origin"], origin_label(origin));
        assert_eq!(
            scope["selected_artifact"]["fact"]["event_id"],
            "artifact-exact"
        );
        assert_eq!(scope["selected_artifact"]["fact"]["worker_id"], WORKER);
        assert_eq!(scope["selected_artifact"]["fact"]["turn_id"], TURN);
        let link = &scope["artifact_links"][0];
        assert_eq!(link["category"], "test");
        assert_eq!(link["result"], "passed");
        assert_eq!(link["fact"]["event_id"], "check-test");
        assert_eq!(link["fact"]["operation_id"], "op-check-test");
        assert_eq!(link["stale"], json!(false));
        assert_eq!(link["ordering_unknown"], json!(false));
        assert_eq!(link["link_state"], "exact");
        assert_eq!(link["linked_artifact"]["artifact_kind"], kind);
        assert_eq!(link["linked_artifact"]["revision"], token);
        assert_eq!(link["linked_artifact"]["origin"], origin_label(origin));
        assert_eq!(
            link["linked_artifact"]["fact"]["event_id"],
            "artifact-exact"
        );
        assert_eq!(link["matches_selected_artifact"], json!(true));
        assert_eq!(link["verdict"], "passed_for_recorded_revision");
        assert_eq!(scope["coverage"]["complete"], json!(true));
        assert_eq!(scope["coverage"]["reasons"], json!([]));
        assert_eq!(scope["contradictions"], json!([]));
        assert!(
            revision_verification(receipt)["remaining_unverified"]
                .as_array()
                .unwrap()
                .iter()
                .any(|line| line
                    .as_str()
                    .unwrap()
                    .contains("present checkout is not verified"))
        );
    }

    // An exact failing check stays distinct from both exact pass and unknown.
    let failed = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-fail",
                100,
                "git_commit",
                &commit_token('f'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-fail")),
            ),
            check("check-fail", 200, "failed"),
            lifecycle("complete", 250, "completed"),
        ],
        Some(WORKER),
    );
    assert_eq!(
        revision_verification(&failed.receipt)["verdict"],
        "failed_for_recorded_revision"
    );
    let scope = scoped(&failed.receipt);
    assert_eq!(scope["artifact_links"][0]["link_state"], "exact");
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "failed_for_recorded_revision"
    );
    assert_eq!(scope["contradictions"][0]["kind"], "failed_check");
}

#[test]
fn timing_only_and_unknown_evidence_never_become_exact_revision_proof() {
    // Chronology-only: a passing check predates a later reported target and
    // carries no artifact link. This is a stale chronological pass, not exact.
    let timing_only = run_standard_receipt(
        vec![
            check("check-pass", 100, "passed"),
            file_change("change-later", 300, 2, &"a".repeat(64)),
        ],
        Some(WORKER),
    );
    assert_eq!(
        revision_verification(&timing_only.receipt)["verdict"],
        "passed_before_later_change"
    );
    assert_ne!(
        revision_verification(&timing_only.receipt)["verdict"],
        "passed_for_recorded_revision"
    );
    let scope = scoped(&timing_only.receipt);
    assert!(scope["selected_artifact"].is_null());
    let link = &scope["artifact_links"][0];
    assert_eq!(link["link_state"], "missing");
    assert_eq!(link["stale"], json!(true));
    assert_eq!(link["changes_after"][0]["event_id"], "change-later");
    assert_eq!(link["verdict"], "passed_before_later_change");
    for expected in [
        "no_recorded_artifact_revision",
        "missing_exact_link",
        "later_change_after_pass",
    ] {
        assert!(
            reasons(scope).contains(&expected),
            "missing {expected} in {:?}",
            reasons(scope)
        );
    }

    // Same-scope artifact presence without an explicit link is still unknown;
    // timing/scope presence is never promoted into an exact link.
    let unlinked = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-unlinked",
                100,
                "workspace",
                &workspace_token('d'),
                ArtifactOrigin::ProducerDeclared,
                None,
            ),
            check("check-pass", 200, "passed"),
            lifecycle("complete", 250, "completed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&unlinked.receipt);
    let scope = scoped(&unlinked.receipt);
    assert_eq!(scope["selected_artifact"]["revision"], workspace_token('d'));
    assert_eq!(scope["artifact_links"][0]["link_state"], "missing");
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert_eq!(scope["coverage"]["complete"], json!(true));
    assert!(reasons(scope).contains(&"missing_exact_link"));
    assert!(!reasons(scope).contains(&"non_exact_link"));

    // Passing check with no artifact revision at all is independently unknown.
    let no_artifact = run_standard_receipt(vec![check("check-pass", 200, "passed")], Some(WORKER));
    assert_unknown_verdict(&no_artifact.receipt);
    let scope = scoped(&no_artifact.receipt);
    assert!(scope["selected_artifact"].is_null());
    assert!(reasons(scope).contains(&"no_recorded_artifact_revision"));
    assert!(reasons(scope).contains(&"missing_exact_link"));
}

#[test]
fn newer_reported_target_and_later_wrong_artifact_pass_do_not_clear_gap() {
    // A newer explicit artifact revision is selected; an earlier exact pass
    // remains exact for the earlier revision only.
    let newer_artifact = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-old",
                100,
                "workspace",
                &workspace_token('a'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass-old")),
            ),
            check("check-pass-old", 150, "passed"),
            artifact_known(
                "artifact-new",
                300,
                "workspace",
                &workspace_token('b'),
                ArtifactOrigin::AuthorizedWorkspaceCapture,
                None,
            ),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&newer_artifact.receipt);
    let scope = scoped(&newer_artifact.receipt);
    assert_eq!(scope["selected_artifact"]["revision"], workspace_token('b'));
    let link = &scope["artifact_links"][0];
    assert_eq!(link["link_state"], "exact");
    assert_eq!(link["linked_artifact"]["revision"], workspace_token('a'));
    assert_eq!(link["matches_selected_artifact"], json!(false));
    assert_eq!(link["verdict"], "other_revision");
    assert!(reasons(scope).contains(&"linked_different_revision"));

    // A later reported target without a new artifact revision is only
    // chronological evidence, never an exact revision match.
    let newer_target_only = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-old",
                100,
                "workspace",
                &workspace_token('a'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass-old")),
            ),
            check("check-pass-old", 150, "passed"),
            file_change("target-later", 300, 2, &"b".repeat(64)),
        ],
        Some(WORKER),
    );
    assert_eq!(
        revision_verification(&newer_target_only.receipt)["verdict"],
        "passed_before_later_change"
    );
    let scope = scoped(&newer_target_only.receipt);
    assert_eq!(scope["artifact_links"][0]["link_state"], "exact");
    assert_eq!(scope["artifact_links"][0]["stale"], json!(true));
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "passed_before_later_change"
    );
    assert_eq!(
        scope["artifact_links"][0]["changes_after"][0]["event_id"],
        "target-later"
    );

    // A later passing check linked to the older revision cannot clear the gap
    // created by the newer selected artifact revision.
    let later_wrong_pass = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-old-pass-1",
                90,
                "git_commit",
                &commit_token('1'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass-1")),
            ),
            artifact_known(
                "artifact-old-pass-2",
                95,
                "git_commit",
                &commit_token('1'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass-2")),
            ),
            check("check-pass-1", 150, "passed"),
            artifact_known(
                "artifact-newer",
                300,
                "git_commit",
                &commit_token('2'),
                ArtifactOrigin::AuthorizedWorkspaceCapture,
                None,
            ),
            check("check-pass-2", 400, "passed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&later_wrong_pass.receipt);
    let scope = scoped(&later_wrong_pass.receipt);
    assert_eq!(scope["selected_artifact"]["revision"], commit_token('2'));
    let links = scope["artifact_links"].as_array().unwrap();
    assert_eq!(links.len(), 1);
    let link = &links[0];
    assert_eq!(link["fact"]["event_id"], "check-pass-2");
    assert_eq!(link["link_state"], "exact");
    assert_eq!(link["linked_artifact"]["revision"], commit_token('1'));
    assert_eq!(link["matches_selected_artifact"], json!(false));
    assert_eq!(link["verdict"], "other_revision");
    assert_eq!(link["stale"], json!(false));
    assert!(reasons(scope).contains(&"linked_different_revision"));
}

#[test]
fn two_worktrees_sharing_paths_and_tokens_stay_isolated_by_exact_worker_scope() {
    let shared_digest = "c".repeat(64);
    let shared_token = workspace_token('e');
    let rows = vec![
        // Two worktrees report the same edited paths (same patch digest/count)
        // and the same opaque workspace token, but belong to distinct workers.
        file_change_worker("change-a", 50, 2, &shared_digest, Some(WORKER)),
        artifact_value(
            "artifact-a",
            100,
            "workspace",
            ArtifactRevisionValue::Known(shared_token.clone()),
            ArtifactOrigin::AuthorizedWorkspaceCapture,
            Some(link_to_check("check-a")),
            Some(WORKER),
        ),
        check_worker("check-a", 200, "passed", Some(WORKER)),
        lifecycle_worker("complete-a", 250, "completed", Some(WORKER)),
        file_change_worker("change-b", 50, 2, &shared_digest, Some(SIBLING)),
        artifact_value(
            "artifact-b",
            100,
            "workspace",
            ArtifactRevisionValue::Known(shared_token.clone()),
            ArtifactOrigin::AuthorizedWorkspaceCapture,
            Some(link_to_check("check-b")),
            Some(SIBLING),
        ),
        check_worker("check-b", 200, "failed", Some(SIBLING)),
        lifecycle_worker("complete-b", 250, "completed", Some(SIBLING)),
    ];

    let worker_a = run_standard_receipt(rows.clone(), Some(WORKER));
    assert_eq!(
        revision_verification(&worker_a.receipt)["verdict"],
        "passed_for_recorded_revision"
    );
    let scope = scoped(&worker_a.receipt);
    assert_eq!(scope["scope"]["worker_id"], WORKER);
    assert_eq!(scope["selected_artifact"]["revision"], shared_token);
    assert_eq!(scope["artifact_links"][0]["fact"]["event_id"], "check-a");
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "passed_for_recorded_revision"
    );
    let worker_a_text = serde_json::to_string(&worker_a.receipt).unwrap();
    assert!(!worker_a_text.contains("check-b"));
    assert!(!worker_a_text.contains("artifact-b"));

    let worker_b = run_standard_receipt(rows, Some(SIBLING));
    assert_eq!(
        revision_verification(&worker_b.receipt)["verdict"],
        "failed_for_recorded_revision"
    );
    let scope = scoped(&worker_b.receipt);
    assert_eq!(scope["scope"]["worker_id"], SIBLING);
    assert_eq!(scope["selected_artifact"]["revision"], shared_token);
    assert_eq!(scope["artifact_links"][0]["fact"]["event_id"], "check-b");
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "failed_for_recorded_revision"
    );
    assert_eq!(scope["contradictions"][0]["kind"], "failed_check");
    let worker_b_text = serde_json::to_string(&worker_b.receipt).unwrap();
    assert!(!worker_b_text.contains("check-a"));
    assert!(!worker_b_text.contains("artifact-a"));
}

#[test]
fn different_commits_and_different_artifact_kinds_never_match_each_other() {
    let commit_a = commit_token('a');
    let commit_b = commit_token('b');
    let different = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-commit-a",
                100,
                "git_commit",
                &commit_a,
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass-a")),
            ),
            check("check-pass-a", 150, "passed"),
            artifact_known(
                "artifact-commit-b",
                300,
                "git_commit",
                &commit_b,
                ArtifactOrigin::AuthorizedWorkspaceCapture,
                None,
            ),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&different.receipt);
    let scope = scoped(&different.receipt);
    assert_eq!(scope["selected_artifact"]["artifact_kind"], "git_commit");
    assert_eq!(scope["selected_artifact"]["revision"], commit_b);
    assert_eq!(
        scope["artifact_links"][0]["linked_artifact"]["revision"],
        commit_a
    );
    assert_eq!(
        scope["artifact_links"][0]["linked_artifact"]["artifact_kind"],
        "git_commit"
    );
    assert_eq!(
        scope["artifact_links"][0]["matches_selected_artifact"],
        json!(false)
    );
    assert_eq!(scope["artifact_links"][0]["verdict"], "other_revision");
    assert!(reasons(scope).contains(&"linked_different_revision"));

    // Equal opaque token text in a different artifact kind is not the same
    // revision: commit identity and diff identity remain kind-qualified.
    let shared_token = format!("opaque:{}", "7".repeat(64));
    let kind_mismatch = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-commit",
                100,
                "git_commit",
                &shared_token,
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
            ),
            check("check-pass", 150, "passed"),
            artifact_known(
                "artifact-diff",
                300,
                "diff",
                &shared_token,
                ArtifactOrigin::AuthorizedWorkspaceCapture,
                None,
            ),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&kind_mismatch.receipt);
    let scope = scoped(&kind_mismatch.receipt);
    assert_eq!(scope["selected_artifact"]["artifact_kind"], "diff");
    assert_eq!(
        scope["artifact_links"][0]["linked_artifact"]["artifact_kind"],
        "git_commit"
    );
    assert_eq!(
        scope["artifact_links"][0]["linked_artifact"]["revision"],
        shared_token
    );
    assert_eq!(
        scope["artifact_links"][0]["matches_selected_artifact"],
        json!(false)
    );
    assert_eq!(scope["artifact_links"][0]["verdict"], "other_revision");
}

#[test]
fn missing_artifact_identity_link_identity_and_session_identity_stay_unknown_or_rejected() {
    // Missing revision token: the target is selected but never exact.
    let unknown_revision = run_standard_receipt(
        vec![
            artifact_value(
                "artifact-unknown-revision",
                100,
                "workspace",
                ArtifactRevisionValue::Unknown,
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
                Some(WORKER),
            ),
            check("check-pass", 200, "passed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&unknown_revision.receipt);
    let scope = scoped(&unknown_revision.receipt);
    assert_eq!(scope["selected_artifact"]["revision_state"], "unknown");
    assert_eq!(scope["selected_artifact"]["revision"], Value::Null);
    assert_eq!(scope["selected_artifact"]["origin"], "producer_declared");
    assert_eq!(scope["artifact_links"][0]["link_state"], "non_exact");
    assert!(scope["artifact_links"][0]["linked_artifact"].is_null());
    assert_eq!(
        scope["artifact_links"][0]["matches_selected_artifact"],
        json!(false)
    );
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"selected_artifact_revision_not_exact"));
    assert!(reasons(scope).contains(&"non_exact_link"));

    // Missing origin: the token is known, but the link basis is unknown.
    let unknown_origin = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-unknown-origin",
                100,
                "workspace",
                &workspace_token('a'),
                ArtifactOrigin::Unknown,
                Some(link_to_check("check-pass")),
            ),
            check("check-pass", 200, "passed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&unknown_origin.receipt);
    let scope = scoped(&unknown_origin.receipt);
    assert_eq!(scope["selected_artifact"]["revision_state"], "known");
    assert_eq!(scope["selected_artifact"]["revision"], workspace_token('a'));
    assert_eq!(scope["selected_artifact"]["origin"], "unknown");
    assert_eq!(scope["artifact_links"][0]["link_state"], "non_exact");
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"selected_artifact_revision_not_exact"));
    assert!(reasons(scope).contains(&"non_exact_link"));

    // A link naming a different operation identity cannot resolve to the check.
    let wrong_link_identity = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-wrong-link",
                100,
                "workspace",
                &workspace_token('b'),
                ArtifactOrigin::ProducerDeclared,
                Some(ArtifactRevisionLink {
                    event_id: "check-pass".into(),
                    revision: 0,
                    operation_id: Some("op-sibling".into()),
                }),
            ),
            check("check-pass", 200, "passed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&wrong_link_identity.receipt);
    assert_eq!(
        wrong_link_identity.receipt["revision_verification"]["unresolved_links"],
        json!(1)
    );
    let scope = scoped(&wrong_link_identity.receipt);
    assert_eq!(scope["artifact_links"][0]["link_state"], "missing");
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"missing_exact_link"));
    assert_eq!(
        metric(
            &wrong_link_identity.snapshot,
            "capability.artifact-revision",
            "Unresolved links"
        ),
        "1"
    );

    // Missing session identity is rejected at the configured plugin admission
    // boundary before any durable evidence exists; failures stay provider-safe.
    let invalid_rows = vec![raw(
        "artifact-missing-session",
        100,
        ObservationIdentity::source(),
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: "workspace".into(),
            revision: ArtifactRevisionValue::Known(workspace_token('c')),
            origin: ArtifactOrigin::ProducerDeclared,
            linked_fact: None,
        }),
    )];
    let (_, snapshot) = snapshot_from_configured_plugin(invalid_rows);
    assert!(snapshot.observations.is_empty());
    assert_eq!(snapshot.failures.len(), 1);
    let message = &snapshot.failures[0].message;
    assert!(
        message.contains("identity is invalid")
            || message.contains("artifact revision observation requires exact session identity"),
        "unexpected admission failure: {message}"
    );
    assert!(!message.contains("sha256:"));

    // A missing turn identity is never joined into an exact-turn review.
    let mut artifact_no_turn = artifact_value(
        "artifact-no-turn",
        100,
        "workspace",
        ArtifactRevisionValue::Known(workspace_token('c')),
        ArtifactOrigin::ProducerDeclared,
        Some(ArtifactRevisionLink {
            event_id: "check-no-turn".into(),
            revision: 0,
            operation_id: Some(op_for("check-no-turn")),
        }),
        Some(WORKER),
    );
    artifact_no_turn.identity.turn_id = None;
    let no_turn_rows = vec![
        artifact_no_turn,
        raw(
            "check-no-turn",
            200,
            identity(Some(WORKER), None, Some(&op_for("check-no-turn"))),
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
    ];
    let no_turn = run_standard_receipt(no_turn_rows, Some(WORKER));
    assert_unknown_verdict(&no_turn.receipt);
    let scope = scoped(&no_turn.receipt);
    assert_eq!(scope["coverage"]["scope_retained"], json!(false));
    assert!(scope["selected_artifact"].is_null());
    assert_eq!(scope["artifact_links"], json!([]));
}

#[test]
fn unrelated_sibling_check_never_validates_selected_scope() {
    let shared_token = workspace_token('f');
    let rows = vec![
        // Selected worker: unlinked artifact and an unlinked failing check.
        artifact_value(
            "artifact-selected",
            100,
            "workspace",
            ArtifactRevisionValue::Known(shared_token.clone()),
            ArtifactOrigin::ProducerDeclared,
            None,
            Some(WORKER),
        ),
        check_worker("check-fail-selected", 200, "failed", Some(WORKER)),
        lifecycle_worker("complete-selected", 250, "completed", Some(WORKER)),
        // Sibling worker: exact passing check for the same token in the same
        // session and turn.
        artifact_value(
            "artifact-sibling",
            100,
            "workspace",
            ArtifactRevisionValue::Known(shared_token.clone()),
            ArtifactOrigin::ProducerDeclared,
            Some(link_to_check("check-pass-sibling")),
            Some(SIBLING),
        ),
        check_worker("check-pass-sibling", 200, "passed", Some(SIBLING)),
        lifecycle_worker("complete-sibling", 250, "completed", Some(SIBLING)),
    ];

    let selected = run_standard_receipt(rows.clone(), Some(WORKER));
    assert_unknown_verdict(&selected.receipt);
    let scope = scoped(&selected.receipt);
    assert_eq!(scope["scope"]["worker_id"], WORKER);
    assert_eq!(
        scope["artifact_links"][0]["fact"]["event_id"],
        "check-fail-selected"
    );
    assert_eq!(scope["artifact_links"][0]["link_state"], "missing");
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"missing_exact_link"));
    assert_eq!(scope["contradictions"][0]["kind"], "failed_check");
    let selected_text = serde_json::to_string(&selected.receipt).unwrap();
    assert!(!selected_text.contains("check-pass-sibling"));
    assert!(!selected_text.contains("artifact-sibling"));

    let sibling = run_standard_receipt(rows, Some(SIBLING));
    assert_eq!(
        revision_verification(&sibling.receipt)["verdict"],
        "passed_for_recorded_revision"
    );
    let scope = scoped(&sibling.receipt);
    assert_eq!(
        scope["artifact_links"][0]["fact"]["event_id"],
        "check-pass-sibling"
    );
    assert_eq!(
        scope["artifact_links"][0]["verdict"],
        "passed_for_recorded_revision"
    );
    let sibling_text = serde_json::to_string(&sibling.receipt).unwrap();
    assert!(!sibling_text.contains("check-fail-selected"));
    assert!(!sibling_text.contains("artifact-selected"));
}

#[test]
fn conflicting_exact_and_mixed_links_never_pick_an_artifact() {
    let conflict = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-commit-a",
                100,
                "git_commit",
                &commit_token('a'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
            ),
            artifact_known(
                "artifact-commit-b",
                110,
                "git_commit",
                &commit_token('b'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
            ),
            check("check-pass", 200, "passed"),
            lifecycle("complete", 250, "completed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&conflict.receipt);
    let scope = scoped(&conflict.receipt);
    assert_eq!(scope["selected_artifact"]["revision"], commit_token('b'));
    let link = &scope["artifact_links"][0];
    assert_eq!(link["fact"]["event_id"], "check-pass");
    assert_eq!(link["link_state"], "conflicting");
    assert!(link["linked_artifact"].is_null());
    assert_eq!(link["matches_selected_artifact"], json!(false));
    assert_eq!(link["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"conflicting_exact_links"));
    assert_eq!(scope["contradictions"], json!([]));

    // One exact link plus one non-exact link to the same check is non-exact;
    // the non-exact candidate is never silently discarded.
    let mixed = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-exact",
                100,
                "workspace",
                &workspace_token('a'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
            ),
            artifact_known(
                "artifact-unknown-origin",
                110,
                "workspace",
                &workspace_token('a'),
                ArtifactOrigin::Unknown,
                Some(link_to_check("check-pass")),
            ),
            check("check-pass", 200, "passed"),
        ],
        Some(WORKER),
    );
    assert_unknown_verdict(&mixed.receipt);
    let scope = scoped(&mixed.receipt);
    let link = &scope["artifact_links"][0];
    assert_eq!(link["link_state"], "non_exact");
    assert!(link["linked_artifact"].is_null());
    assert_eq!(link["matches_selected_artifact"], json!(false));
    assert_eq!(link["verdict"], "revision_unknown");
    assert!(reasons(scope).contains(&"non_exact_link"));
}

#[test]
fn configured_plugin_rows_without_links_never_infer_artifact_identity_from_scope() {
    // Reusable E2-shaped synthetic input: a completed run has an exact
    // recorded revision observation and a passing check in one exact scope,
    // but the producer supplied no explicit link. Scope and timing alone must
    // remain unknown.
    let rows = vec![
        artifact_known(
            "artifact-scope-only",
            100,
            "workspace",
            &workspace_token('9'),
            ArtifactOrigin::ProducerDeclared,
            None,
        ),
        check("check-pass", 200, "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let run = run_standard_receipt(rows, Some(WORKER));
    assert_unknown_verdict(&run.receipt);
    let scope = scoped(&run.receipt);
    assert_eq!(scope["selected_artifact"]["revision"], workspace_token('9'));
    assert_eq!(scope["selected_artifact"]["origin"], "producer_declared");
    assert_eq!(scope["coverage"]["complete"], json!(true));
    assert_eq!(scope["artifact_links"][0]["link_state"], "missing");
    assert_eq!(scope["artifact_links"][0]["verdict"], "revision_unknown");
    assert!(
        revision_verification(&run.receipt)["next_human_action"]
            .as_str()
            .unwrap()
            .contains("missing revision link")
    );

    // Negative control for the same synthetic input: adding only the explicit
    // link changes the result to exact revision proof, while still not
    // claiming the current checkout is verified.
    let linked = run_standard_receipt(
        vec![
            artifact_known(
                "artifact-scope-only",
                100,
                "workspace",
                &workspace_token('9'),
                ArtifactOrigin::ProducerDeclared,
                Some(link_to_check("check-pass")),
            ),
            check("check-pass", 200, "passed"),
            lifecycle("complete", 250, "completed"),
        ],
        Some(WORKER),
    );
    assert_eq!(
        revision_verification(&linked.receipt)["verdict"],
        "passed_for_recorded_revision"
    );
    assert_eq!(
        revision_verification(&linked.receipt)["current_worktree_verified"],
        json!(false)
    );
    assert_eq!(
        scoped(&linked.receipt)["artifact_links"][0]["verdict"],
        "passed_for_recorded_revision"
    );
}
