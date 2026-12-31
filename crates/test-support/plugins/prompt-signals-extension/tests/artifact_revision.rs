//! Synthetic artifact/revision producer and configured plugin contract tests.

use agenturm_kernel::artifact_revision::{ArtifactRevisionCapability, project_artifact_revisions};
use agenturm_kernel::evidence_contracts::{ArtifactRevisionOrigin, EvidenceBasis};
use agenturm_kernel::{
    ExtensionId, ExtensionPlugin, Harness, Kernel, ObservationKind, RawObservation,
    RegistrationError,
};
use agenturm_runtime::{ObservationV1Decoder, SourceBatchDecoder};
use serde::Deserialize;
use serde_json::Value;

const NATIVE_RECORD: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/artifact_revision/native_record.jsonl"
));
const PRODUCER_BATCH: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/artifact_revision/producer_batch.json"
));
const CONFIGURED_PLUGIN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/artifact_revision/configured_plugin.json"
));

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredPluginFixture {
    contract_version: u16,
    plugin_id: String,
    capability_id: String,
    source_id: String,
}

fn configured_plugin() -> ConfiguredPluginFixture {
    let fixture: ConfiguredPluginFixture =
        serde_json::from_str(CONFIGURED_PLUGIN).expect("parse synthetic configured plugin fixture");
    assert_eq!(fixture.contract_version, 1);
    fixture
}

fn decoded_rows(source_id: &str) -> Vec<RawObservation> {
    ObservationV1Decoder
        .decode_batch(PRODUCER_BATCH, source_id)
        .expect("synthetic producer batch decodes through normal protocol admission")
        .observations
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

fn plugin_from_fixture() -> SyntheticArtifactPlugin {
    let fixture = configured_plugin();
    let source_id = ExtensionId::parse(fixture.source_id.clone()).unwrap();
    SyntheticArtifactPlugin {
        plugin_id: ExtensionId::parse(fixture.plugin_id).unwrap(),
        capability_id: ExtensionId::parse(fixture.capability_id).unwrap(),
        source_id,
        rows: decoded_rows(&fixture.source_id),
    }
}

#[test]
fn synthetic_producer_fixture_decodes_to_exact_recorded_link() {
    let fixture = configured_plugin();
    let rows = decoded_rows(&fixture.source_id);
    assert_eq!(rows.len(), 2);
    assert!(matches!(
        &rows[0].kind,
        ObservationKind::Check { category, result }
            if category == "test" && result == "passed"
    ));
    assert!(matches!(
        &rows[1].kind,
        ObservationKind::ArtifactRevision(artifact)
            if artifact.artifact_kind == "workspace"
                && artifact.linked_fact.as_ref().is_some_and(|link| {
                    link.event_id == "check-pass-a" && link.revision == 0
                })
    ));

    let plugin = plugin_from_fixture();
    let capability_id = plugin.capability_id.clone();
    let mut kernel = Kernel::new();
    let before = kernel.refresh();
    assert!(before.observations.is_empty());
    assert!(before.metrics.is_empty());
    kernel
        .register_plugin(plugin)
        .expect("configured synthetic plugin registers through the normal path");

    let snapshot = kernel.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert_eq!(snapshot.observations.len(), 2);

    let projection = project_artifact_revisions(&snapshot.observations, None);
    assert_eq!(projection.artifact_revisions.len(), 1);
    assert_eq!(projection.links.len(), 1);
    assert_eq!(projection.unresolved_links, 0);
    let artifact = &projection.artifact_revisions[0];
    assert_eq!(artifact.origin, ArtifactRevisionOrigin::ProducerDeclared);
    assert_eq!(
        artifact.known_revision().map(|token| token.as_str()),
        Some("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    let link = &projection.links[0];
    assert_eq!(link.basis, EvidenceBasis::Recorded);
    assert_eq!(link.fact.event_id, "check-pass-a");
    assert_eq!(link.fact.operation_id.as_deref(), Some("op-check-a"));
    let exact = link
        .exact_recorded_artifact()
        .expect("same-revision producer link is exact");
    assert_eq!(exact, artifact);
    assert!(exact.same_revision(artifact));

    let rows = snapshot.metrics.get(&capability_id).unwrap();
    let metric = |label: &str| {
        rows.iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
            .unwrap_or_else(|| panic!("missing metric {label}"))
    };
    assert_eq!(metric("Artifact revisions"), "1");
    assert_eq!(metric("Exact recorded links"), "1");
    assert_eq!(metric("Non-exact links"), "0");

    let serialized = serde_json::to_string(&projection.links).unwrap();
    assert!(!serialized.contains("PRIVATE"));
    assert!(!serialized.contains("/tmp"));
    let native_lower = NATIVE_RECORD.to_ascii_lowercase();
    for forbidden in ["prompt", "command", "stdout", "stderr", "private_path"] {
        assert!(
            !native_lower.contains(forbidden),
            "native fixture has {forbidden}"
        );
    }
    let batch: Value = serde_json::from_str(PRODUCER_BATCH).unwrap();
    assert_eq!(batch["source_id"], fixture.source_id);
}

#[test]
fn configured_plugin_registers_neutral_identities_without_provider_branch() {
    let plugin = plugin_from_fixture();
    let plugin_id = plugin.plugin_id.clone();
    let capability_id = plugin.capability_id.clone();
    let source_id = plugin.source_id.clone();
    let mut kernel = Kernel::new();
    kernel
        .register_plugin(plugin.clone())
        .expect("primary configured plugin registers");
    assert!(matches!(
        kernel.register_plugin(plugin),
        Err(RegistrationError::DuplicateId(_))
    ));
    let snapshot = kernel.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert_eq!(snapshot.observations.len(), 2);
    let rows = snapshot.metrics.get(&capability_id).unwrap();
    let exact = rows
        .iter()
        .find(|row| row.label == "Exact recorded links")
        .map(|row| row.value.as_str());
    assert_eq!(exact, Some("1"));

    let alternate = SyntheticArtifactPlugin {
        plugin_id: ExtensionId::parse("fixture.zeta-artifact-revision-alt").unwrap(),
        capability_id: ExtensionId::parse("capability.zeta-artifact-revision-alt").unwrap(),
        source_id: ExtensionId::parse("harness.zeta-artifact-revision-alt").unwrap(),
        rows: decoded_rows(source_id.as_str()),
    };
    let mut alternate_kernel = Kernel::new();
    alternate_kernel
        .register_plugin(alternate.clone())
        .expect("alternate neutral configured plugin registers identically");
    let alternate_snapshot = alternate_kernel.refresh();
    assert!(
        alternate_snapshot.failures.is_empty(),
        "{:?}",
        alternate_snapshot.failures
    );
    assert_eq!(alternate_snapshot.observations.len(), 2);
    assert!(
        alternate_snapshot
            .observations
            .iter()
            .all(|row| row.harness_id == alternate.source_id)
    );
    let rows = alternate_snapshot
        .metrics
        .get(&alternate.capability_id)
        .unwrap();
    let exact = rows
        .iter()
        .find(|row| row.label == "Exact recorded links")
        .map(|row| row.value.as_str());
    assert_eq!(exact, Some("1"));
    assert_eq!(plugin_id.as_str(), "fixture.artifact-revision");
    for bundled in [
        "codex",
        "claude",
        "kiro",
        "opencode",
        "harness.codex",
        "harness.pi",
    ] {
        assert!(
            !CONFIGURED_PLUGIN.contains(bundled),
            "configured fixture names bundled provider {bundled}"
        );
    }
}
