//! Shared synthetic evidence-contract fixtures, compatibility, and configured
//! plugin registration tests. Every fixture is synthetic and local.

use agenturm_kernel::evidence_contracts::{
    ArtifactKind, ArtifactLinkEvidence, ArtifactRevision, ArtifactRevisionOrigin,
    ArtifactRevisionToken, CaptureClass, CaptureClassCoverage, CaptureCoverage, CaptureReason,
    CaptureState, EVIDENCE_CONTRACT_VERSION, EvidenceBasis, EvidenceReference,
    EvidenceReferenceKind, EvidenceReferenceRole, fact_scope,
};
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{
    CheckFact, CheckResult, CoverageReason, CoverageState, FactRef, SummaryValue,
    WORK_SUMMARY_CONTRACT_VERSION, WorkSummary,
};
use agenturm_kernel::{
    Capability, ExtensionId, ExtensionPlugin, Harness, Kernel, MetricRow, Observation,
    ObservationIdentity, ObservationKind, ObservationScope, RawObservation, RegistrationError,
};
use agenturm_protocol::observation::{ObservationBatch, ObservationFact};
use serde::Deserialize;
use serde_json::{Value, json};

const CASES_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/evidence_contracts/cases.json"
));
const COMPATIBILITY_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/evidence_contracts/compatibility.json"
));
const CONFIGURED_PLUGIN_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/evidence_contracts/configured_plugin.json"
));

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CasesFixture {
    contract_version: u16,
    cases: Vec<CaseFixture>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFixture {
    name: String,
    #[serde(default)]
    artifact_revisions: Vec<ArtifactRevision>,
    #[serde(default)]
    artifact_links: Vec<ArtifactLinkEvidence>,
    #[serde(default)]
    checks: Vec<CheckFact>,
    #[serde(default)]
    capture: Vec<CaptureCoverage>,
    #[serde(default)]
    review_evidence: Vec<EvidenceReference>,
}

fn load_cases() -> CasesFixture {
    let fixture: CasesFixture =
        serde_json::from_str(CASES_JSON).expect("parse synthetic evidence-contract cases");
    assert_eq!(fixture.contract_version, EVIDENCE_CONTRACT_VERSION);
    fixture
}

fn fixture_case<'a>(fixture: &'a CasesFixture, name: &str) -> &'a CaseFixture {
    fixture
        .cases
        .iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("missing synthetic case {name}"))
}

fn link_for<'a>(case: &'a CaseFixture, event_id: &str) -> &'a ArtifactLinkEvidence {
    case.artifact_links
        .iter()
        .find(|link| link.fact.event_id == event_id)
        .unwrap_or_else(|| panic!("missing link for {event_id}"))
}

fn scope(source_id: &str, session_id: &str, worker_id: &str, turn_id: &str) -> OutcomeScopeKey {
    OutcomeScopeKey {
        source_id: ExtensionId::parse(source_id).unwrap(),
        session_id: session_id.into(),
        worker_id: Some(worker_id.into()),
        turn_id: Some(turn_id.into()),
    }
}

#[test]
fn synthetic_fixture_covers_required_scenarios_and_roundtrips() {
    let fixture = load_cases();
    let names: Vec<&str> = fixture
        .cases
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    for required in [
        "same_revision_pass",
        "pass_before_edit",
        "failed_same_revision",
        "missing_revision",
        "inferred_scope_and_withheld_links",
        "partial_capture",
        "duplicate_session_ids_across_sources",
        "reused_turn_ids_across_workers",
    ] {
        assert!(names.contains(&required), "missing case {required}");
    }
    for entry in &fixture.cases {
        let encoded = serde_json::to_string(&entry.artifact_revisions).unwrap();
        let decoded: Vec<ArtifactRevision> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.artifact_revisions, "{}", entry.name);
        let encoded = serde_json::to_string(&entry.artifact_links).unwrap();
        let decoded: Vec<ArtifactLinkEvidence> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.artifact_links, "{}", entry.name);
        let encoded = serde_json::to_string(&entry.capture).unwrap();
        let decoded: Vec<CaptureCoverage> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.capture, "{}", entry.name);
        let encoded = serde_json::to_string(&entry.review_evidence).unwrap();
        let decoded: Vec<EvidenceReference> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.review_evidence, "{}", entry.name);
    }
}

#[test]
fn synthetic_same_revision_pass_is_recorded_exact() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "same_revision_pass");
    let artifact = &case.artifact_revisions[0];
    let check = &case.checks[0];
    assert_eq!(check.result, CheckResult::Passed);
    let link = &case.artifact_links[0];
    assert_eq!(link.basis, EvidenceBasis::Recorded);
    assert_eq!(link.fact, check.fact);
    let exact = link
        .exact_recorded_artifact()
        .expect("same-revision pass is an exact recorded artifact link");
    assert_eq!(exact, artifact);
    assert_eq!(exact.artifact_kind.as_str(), "workspace");
    assert_eq!(exact.origin, ArtifactRevisionOrigin::ProducerDeclared);
    assert!(exact.revision.is_known());
    assert_eq!(
        link.scope(),
        Some(scope(
            "harness.fixture.alpha",
            "session-shared-7c1e",
            "worker-alpha",
            "turn-shared-9f02"
        ))
    );
    assert_eq!(artifact.scope(), link.scope());
    assert!(case.review_evidence.iter().any(|reference| {
        reference.kind == EvidenceReferenceKind::Check
            && reference.role == EvidenceReferenceRole::Primary
            && reference.fact == check.fact
    }));
    assert!(case.review_evidence.iter().any(|reference| {
        reference.kind == EvidenceReferenceKind::ArtifactRevision && reference.fact == artifact.fact
    }));
}

#[test]
fn synthetic_pass_before_edit_does_not_validate_later_revision() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "pass_before_edit");
    assert_eq!(case.artifact_revisions.len(), 2);
    let check_link = link_for(case, "check-pass-before-edit");
    let edit_link = link_for(case, "edit-after-pass");
    assert_eq!(case.checks[0].result, CheckResult::Passed);
    let check_artifact = check_link
        .exact_recorded_artifact()
        .expect("earlier pass was recorded for its own revision");
    let later_artifact = edit_link
        .exact_recorded_artifact()
        .expect("later edit records its own revision");
    assert!(!check_artifact.same_revision(later_artifact));
    assert_eq!(
        check_artifact.origin,
        ArtifactRevisionOrigin::ProducerDeclared
    );
    assert_eq!(
        later_artifact.origin,
        ArtifactRevisionOrigin::AuthorizedWorkspaceCapture
    );
    let check_at = check_link.fact.observed_at_unix_ns.unwrap();
    let edit_at = edit_link.fact.observed_at_unix_ns.unwrap();
    assert!(edit_at > check_at);
    // The earlier passing check cannot become a current-worktree claim for a
    // later revision, and no inferred link is promoted to exact.
    assert_eq!(check_link.exact_recorded_artifact(), Some(check_artifact));
    assert!(!check_artifact.same_revision(later_artifact));
    assert!(case.review_evidence.iter().any(|reference| {
        reference.kind == EvidenceReferenceKind::Change
            && reference.role == EvidenceReferenceRole::Contradicting
            && reference.fact == edit_link.fact
    }));
}

#[test]
fn synthetic_failed_same_revision_preserves_failure_with_exact_link() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "failed_same_revision");
    let check = &case.checks[0];
    assert_eq!(check.result, CheckResult::Failed);
    let link = &case.artifact_links[0];
    let exact = link
        .exact_recorded_artifact()
        .expect("exact recorded artifact");
    assert_eq!(exact, &case.artifact_revisions[0]);
    assert_eq!(link.fact, check.fact);
    assert!(exact.revision.is_known());
}

#[test]
fn synthetic_missing_revision_and_withheld_stay_explicit() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "missing_revision");
    let missing = &case.artifact_revisions[0];
    let withheld = &case.artifact_revisions[1];
    assert_eq!(missing.revision, SummaryValue::Unknown);
    assert_eq!(missing.origin, ArtifactRevisionOrigin::Unknown);
    assert_eq!(withheld.revision, SummaryValue::Withheld);
    assert_eq!(withheld.origin, ArtifactRevisionOrigin::Withheld);
    assert_eq!(missing.known_revision(), None);
    assert_eq!(withheld.known_revision(), None);
    assert!(!missing.same_revision(missing));
    let link = &case.artifact_links[0];
    assert_eq!(link.basis, EvidenceBasis::Recorded);
    // A recorded link to an artifact whose revision is missing is still not
    // an exact revision proof.
    assert_eq!(link.exact_recorded_artifact(), None);
}

#[test]
fn synthetic_inferred_scope_and_withheld_links_are_never_exact() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "inferred_scope_and_withheld_links");
    assert_eq!(case.artifact_links.len(), 3);
    assert_eq!(
        case.artifact_links[0].basis,
        EvidenceBasis::InferredFromScope
    );
    assert_eq!(case.artifact_links[1].basis, EvidenceBasis::Withheld);
    assert_eq!(case.artifact_links[2].basis, EvidenceBasis::Unknown);
    for link in &case.artifact_links {
        assert_eq!(link.exact_recorded_artifact(), None);
    }
    assert!(case.artifact_links[0].basis.is_inferred_from_scope());
    assert!(case.artifact_links[1].basis.is_withheld());
    assert_eq!(case.artifact_links[1].artifact, SummaryValue::Withheld);
    assert_eq!(case.artifact_links[2].artifact, SummaryValue::Unknown);
    // Inferred scope is never promoted merely because the attached artifact
    // revision is known.
    assert!(matches!(
        &case.artifact_links[0].artifact,
        SummaryValue::Known(artifact) if artifact.revision.is_known()
    ));
    assert_eq!(
        case.artifact_links[0].scope(),
        Some(scope(
            "harness.fixture.alpha",
            "session-shared-7c1e",
            "worker-alpha",
            "turn-shared-9f02"
        ))
    );
}

#[test]
fn synthetic_partial_capture_keeps_unsupported_separate_from_zero() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "partial_capture");
    assert_eq!(case.capture.len(), 1);
    let capture = &case.capture[0];
    assert!(capture.is_valid());
    assert!(!capture.is_complete());
    assert_eq!(capture.state, CaptureState::Partial);
    assert_eq!(capture.evidence.state, CoverageState::Partial);
    assert!(capture.evidence.page_truncated);
    assert!(capture.evidence.collection_truncated);
    assert_eq!(capture.evidence.retained_observations, Some(12));
    assert_eq!(capture.evidence.receipt_sequence, Some(4));
    assert!(capture.has_evidence_reason(CoverageReason::EarlierObservationsOmitted));
    assert!(capture.has_evidence_reason(CoverageReason::CollectionLimitReached));
    assert!(
        capture
            .reasons
            .contains(&CaptureReason::UnsupportedBySource)
    );

    let unsupported = capture.class(CaptureClass::Commands).unwrap();
    assert_eq!(unsupported.state, CaptureState::Unsupported);
    assert_eq!(unsupported.observed, SummaryValue::NotApplicable);
    assert_eq!(unsupported.expected, SummaryValue::NotApplicable);
    assert!(!matches!(unsupported.observed, SummaryValue::Known(0)));
    assert!(!matches!(unsupported.expected, SummaryValue::Known(0)));

    assert_eq!(
        capture.class(CaptureClass::ReportedEdits).unwrap().state,
        CaptureState::MetadataOnly
    );
    assert_eq!(
        capture.class(CaptureClass::RevisionLinks).unwrap().state,
        CaptureState::Unavailable
    );
    assert_eq!(
        capture.class(CaptureClass::Checks).unwrap().state,
        CaptureState::Captured
    );
    assert_eq!(
        capture.scope.outcome_scope(),
        Some(scope(
            "harness.fixture.alpha",
            "session-shared-7c1e",
            "worker-alpha",
            "turn-shared-9f02"
        ))
    );

    // Negative control: the same contract marks unsupported zero counts
    // invalid and never lets a complete capture read as partial.
    let mut zero_unsupported = unsupported.clone();
    zero_unsupported.observed = SummaryValue::Known(0);
    assert!(!zero_unsupported.is_valid());
    let complete = CaptureCoverage {
        state: CaptureState::Captured,
        evidence: agenturm_kernel::work_summary::EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(1),
            receipt_sequence: Some(1),
            snapshot_id: capture.scope.snapshot_id,
            reasons: Vec::new(),
        },
        classes: vec![CaptureClassCoverage {
            class: CaptureClass::Checks,
            state: CaptureState::Captured,
            observed: SummaryValue::Known(1),
            expected: SummaryValue::Known(1),
            reasons: Vec::new(),
        }],
        classes_truncated: false,
        reasons: Vec::new(),
        ..capture.clone()
    };
    assert!(complete.is_valid());
    assert!(complete.is_complete());
}

#[test]
fn synthetic_duplicate_session_ids_across_sources_never_merge() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "duplicate_session_ids_across_sources");
    assert_eq!(case.artifact_revisions.len(), 2);
    assert_eq!(case.artifact_links.len(), 2);
    for artifact in &case.artifact_revisions {
        assert_eq!(
            artifact.fact.session_id.as_deref(),
            Some("session-shared-7c1e")
        );
        assert_eq!(artifact.fact.turn_id.as_deref(), Some("turn-shared-9f02"));
    }
    let alpha = &case.artifact_revisions[0];
    let beta = &case.artifact_revisions[1];
    assert_eq!(alpha.fact.source_id.as_str(), "harness.fixture.alpha");
    assert_eq!(beta.fact.source_id.as_str(), "harness.fixture.beta");
    let alpha_scope = alpha.scope().unwrap();
    let beta_scope = beta.scope().unwrap();
    assert_eq!(alpha_scope.session_id, beta_scope.session_id);
    assert_ne!(alpha_scope, beta_scope);
    assert_ne!(alpha_scope.source_id, beta_scope.source_id);
    assert!(!alpha.same_revision(beta));

    let alpha_link = link_for(case, "check-alpha");
    let beta_link = link_for(case, "check-beta");
    assert_eq!(
        alpha_link.exact_recorded_artifact(),
        Some(alpha),
        "alpha check links only the alpha artifact"
    );
    assert_eq!(
        beta_link.exact_recorded_artifact(),
        Some(beta),
        "beta check links only the beta artifact"
    );
    assert_ne!(alpha_link.scope(), beta_link.scope());
    assert_eq!(case.checks[0].result, CheckResult::Passed);
    assert_eq!(case.checks[1].result, CheckResult::Failed);
    assert_eq!(
        case.checks[0].fact.source_id.as_str(),
        "harness.fixture.alpha"
    );
    assert_eq!(
        case.checks[1].fact.source_id.as_str(),
        "harness.fixture.beta"
    );
    // Review references preserve each source rather than joining on the
    // duplicate session identifier.
    assert_eq!(case.review_evidence.len(), 2);
    assert_ne!(
        case.review_evidence[0].scope(),
        case.review_evidence[1].scope()
    );
}

#[test]
fn synthetic_reused_turn_ids_across_workers_never_merge() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "reused_turn_ids_across_workers");
    assert_eq!(case.artifact_revisions.len(), 2);
    let worker_a = &case.artifact_revisions[0];
    let worker_b = &case.artifact_revisions[1];
    assert_eq!(worker_a.fact.source_id, worker_b.fact.source_id);
    assert_eq!(worker_a.fact.session_id, worker_b.fact.session_id);
    assert_eq!(worker_a.fact.turn_id, worker_b.fact.turn_id);
    assert_eq!(worker_a.fact.turn_id.as_deref(), Some("turn-reused-4b5c"));
    assert_eq!(worker_a.fact.worker_id.as_deref(), Some("worker-a"));
    assert_eq!(worker_b.fact.worker_id.as_deref(), Some("worker-b"));
    let scope_a = worker_a.scope().unwrap();
    let scope_b = worker_b.scope().unwrap();
    assert_eq!(scope_a.turn_id, scope_b.turn_id);
    assert_ne!(scope_a.worker_id, scope_b.worker_id);
    assert_ne!(scope_a, scope_b);
    assert!(!worker_a.same_revision(worker_b));
    assert_eq!(
        link_for(case, "check-worker-a").exact_recorded_artifact(),
        Some(worker_a)
    );
    assert_eq!(
        link_for(case, "check-worker-b").exact_recorded_artifact(),
        Some(worker_b)
    );
    assert_eq!(case.checks[0].result, CheckResult::Passed);
    assert_eq!(case.checks[1].result, CheckResult::Failed);
    assert_eq!(case.review_evidence.len(), 2);
    assert_ne!(
        case.review_evidence[0].scope(),
        case.review_evidence[1].scope()
    );
    assert_eq!(
        fact_scope(&case.checks[0].fact),
        Some(scope(
            "harness.fixture.alpha",
            "session-shared-7c1e",
            "worker-a",
            "turn-reused-4b5c"
        ))
    );
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompatibilityFixture {
    contract_version: u16,
    legacy_work_summary: Value,
    legacy_observation_batch: Value,
}

fn load_compatibility() -> CompatibilityFixture {
    let fixture: CompatibilityFixture =
        serde_json::from_str(COMPATIBILITY_JSON).expect("parse compatibility fixture");
    assert_eq!(fixture.contract_version, EVIDENCE_CONTRACT_VERSION);
    fixture
}

#[test]
fn legacy_payloads_deserialize_and_unknown_fields_still_fail() {
    let fixture = load_compatibility();

    let summary: WorkSummary = serde_json::from_value(fixture.legacy_work_summary.clone())
        .expect("legacy work summary payload deserializes");
    assert_eq!(summary.contract_version, WORK_SUMMARY_CONTRACT_VERSION);
    assert_eq!(
        summary.scope.source_session.source_id.as_str(),
        "harness.fixture.legacy"
    );
    assert_eq!(summary.scope.source_session.session_id, "legacy-session");
    assert_eq!(summary.task, SummaryValue::Unknown);
    assert_eq!(summary.pending_request, SummaryValue::Unknown);
    assert_eq!(summary.verification, SummaryValue::Unknown);
    assert_eq!(summary.evidence_coverage.state, CoverageState::Complete);
    assert!(summary.evidence_refs.is_empty());
    // Old payloads still serialize back into the same contract version.
    let reencoded = serde_json::to_value(&summary).unwrap();
    let decoded: WorkSummary = serde_json::from_value(reencoded).unwrap();
    assert_eq!(decoded, summary);

    let batch: ObservationBatch = serde_json::from_value(fixture.legacy_observation_batch.clone())
        .expect("legacy observation batch payload deserializes");
    assert_eq!(batch.protocol(), 1);
    assert_eq!(batch.source_id, "harness.fixture.legacy");
    assert_eq!(batch.cursor, "legacy-cursor-1");
    assert_eq!(batch.records.len(), 2);
    assert_eq!(batch.records[0].event_id, "legacy-usage-1");
    assert!(matches!(
        &batch.records[0].fact,
        ObservationFact::Usage(usage)
            if usage.input_tokens == Some(2) && usage.output_tokens == Some(1)
    ));
    assert_eq!(batch.records[1].event_id, "legacy-check-1");
    assert!(matches!(
        &batch.records[1].fact,
        ObservationFact::Check(check)
            if check.category == "test" && check.result == "passed"
    ));

    // Unknown fields continue to fail closed at every legacy boundary.
    let mut unknown_summary = fixture.legacy_work_summary.clone();
    unknown_summary
        .as_object_mut()
        .unwrap()
        .insert("unknown_contract_field".into(), json!(true));
    assert!(serde_json::from_value::<WorkSummary>(unknown_summary).is_err());

    let mut unknown_coverage = fixture.legacy_work_summary.clone();
    unknown_coverage["evidence_coverage"]
        .as_object_mut()
        .unwrap()
        .insert("unknown_coverage_field".into(), json!("PRIVATE_SENTINEL"));
    let error = serde_json::from_value::<WorkSummary>(unknown_coverage).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_SENTINEL"));

    let mut unknown_batch = fixture.legacy_observation_batch.clone();
    unknown_batch
        .as_object_mut()
        .unwrap()
        .insert("unknown_batch_field".into(), json!(true));
    assert!(serde_json::from_value::<ObservationBatch>(unknown_batch).is_err());

    let mut unknown_record = fixture.legacy_observation_batch.clone();
    unknown_record["records"][0]
        .as_object_mut()
        .unwrap()
        .insert("unknown_record_field".into(), json!("PRIVATE_SENTINEL"));
    let error = serde_json::from_value::<ObservationBatch>(unknown_record).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_SENTINEL"));

    let mut unknown_payload = fixture.legacy_observation_batch.clone();
    unknown_payload["records"][0]["payload"]
        .as_object_mut()
        .unwrap()
        .insert("unknown_payload_field".into(), json!("PRIVATE_SENTINEL"));
    let error = serde_json::from_value::<ObservationBatch>(unknown_payload).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_SENTINEL"));
}

#[test]
fn new_contract_records_reject_unknown_fields_and_private_text() {
    let fixture = load_cases();
    let case = fixture_case(&fixture, "same_revision_pass");

    let mut artifact = serde_json::to_value(&case.artifact_revisions[0]).unwrap();
    artifact
        .as_object_mut()
        .unwrap()
        .insert("raw_prompt".into(), json!("PRIVATE_PROMPT_SENTINEL"));
    let error = serde_json::from_value::<ArtifactRevision>(artifact).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_PROMPT_SENTINEL"));

    let mut link = serde_json::to_value(&case.artifact_links[0]).unwrap();
    link.as_object_mut()
        .unwrap()
        .insert("raw_command".into(), json!("PRIVATE_COMMAND_SENTINEL"));
    let error = serde_json::from_value::<ArtifactLinkEvidence>(link).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_COMMAND_SENTINEL"));

    let capture_case = fixture_case(&fixture, "partial_capture");
    let mut capture = serde_json::to_value(&capture_case.capture[0]).unwrap();
    capture
        .as_object_mut()
        .unwrap()
        .insert("raw_payload".into(), json!("PRIVATE_PAYLOAD_SENTINEL"));
    let error = serde_json::from_value::<CaptureCoverage>(capture).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_PAYLOAD_SENTINEL"));

    let mut reference =
        serde_json::to_value(&fixture_case(&fixture, "same_revision_pass").review_evidence[0])
            .unwrap();
    reference
        .as_object_mut()
        .unwrap()
        .insert("raw_path".into(), json!("/tmp/PRIVATE_PATH_SENTINEL"));
    let error = serde_json::from_value::<EvidenceReference>(reference).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE_PATH_SENTINEL"));

    // Path-like or free-text revision tokens are rejected by deserialization
    // without echoing the rejected value.
    let mut artifact = serde_json::to_value(&case.artifact_revisions[0]).unwrap();
    artifact["revision"]["value"] = json!("/private/worktree/src/lib.rs");
    let error = serde_json::from_value::<ArtifactRevision>(artifact).unwrap_err();
    assert!(!error.to_string().contains("private"));
    assert!(!error.to_string().contains("src/lib.rs"));

    let mut artifact = serde_json::to_value(&case.artifact_revisions[0]).unwrap();
    artifact["artifact_kind"] = json!("raw command text");
    let error = serde_json::from_value::<ArtifactRevision>(artifact).unwrap_err();
    assert!(!error.to_string().contains("raw command text"));

    // The new-contract fixtures and serialized contracts contain no raw
    // prompt, command, path, or payload keys.
    for fixture_text in [CASES_JSON, CONFIGURED_PLUGIN_JSON] {
        for forbidden in [
            "\"prompt\"",
            "\"command\"",
            "\"payload\"",
            "\"diff\"",
            "\"stdout\"",
            "\"stderr\"",
        ] {
            assert!(!fixture_text.contains(forbidden), "fixture has {forbidden}");
        }
    }
    // The legacy wire fixture carries only its pre-existing envelope keys.
    for forbidden in [
        "\"prompt\"",
        "\"command\"",
        "\"diff\"",
        "\"stdout\"",
        "\"stderr\"",
        "\"content\"",
    ] {
        assert!(
            !COMPATIBILITY_JSON.contains(forbidden),
            "legacy fixture has {forbidden}"
        );
    }
    let serialized = serde_json::to_string(&case.capture).unwrap();
    assert!(!serialized.contains("PRIVATE"));
}

#[derive(Clone)]
struct EvidencePlugin {
    plugin_id: ExtensionId,
    capability_id: ExtensionId,
    source_id: ExtensionId,
}

impl ExtensionPlugin for EvidencePlugin {
    fn id(&self) -> ExtensionId {
        self.plugin_id.clone()
    }

    fn register(&self, kernel: &mut Kernel) -> Result<(), String> {
        kernel
            .register_harness(self.source_id.clone(), SyntheticEvidenceHarness)
            .map_err(|error| error.to_string())?;
        kernel
            .register_capability(self.capability_id.clone(), SyntheticEvidenceCapability)
            .map_err(|error| error.to_string())
    }
}

struct SyntheticEvidenceHarness;

impl Harness for SyntheticEvidenceHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(vec![RawObservation {
            event_id: "synthetic-plugin-check".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some("session-synthetic-plugin".into()),
                worker_id: Some("worker-synthetic-plugin".into()),
                turn_id: Some("turn-synthetic-plugin".into()),
                operation_id: Some("op-synthetic-plugin".into()),
            },
            observed_at_unix_ns: 200,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        }])
    }
}

struct SyntheticEvidenceCapability;

impl Capability for SyntheticEvidenceCapability {
    fn evaluate(&self, observations: &[Observation]) -> Result<Vec<MetricRow>, String> {
        let mut exact = 0_u64;
        let mut non_exact = 0_u64;
        for observation in observations {
            let fact = FactRef::from_observation(observation, None);
            let revision = ArtifactRevisionToken::parse(format!("sha256:{}", "a".repeat(64)))
                .map_err(|error| error.to_string())?;
            let artifact = ArtifactRevision {
                artifact_kind: ArtifactKind::parse("workspace")
                    .map_err(|error| error.to_string())?,
                revision: SummaryValue::Known(revision),
                origin: ArtifactRevisionOrigin::ProducerDeclared,
                fact: fact.clone(),
            };
            // Inferred scope links are deliberately exercised through the
            // normal capability path and must never be counted as exact.
            let link = ArtifactLinkEvidence {
                basis: EvidenceBasis::InferredFromScope,
                fact,
                artifact: SummaryValue::Known(artifact),
            };
            if link.exact_recorded_artifact().is_some() {
                exact += 1;
            } else {
                non_exact += 1;
            }
        }
        Ok(vec![
            MetricRow {
                label: "Contract version".into(),
                value: EVIDENCE_CONTRACT_VERSION.to_string(),
            },
            MetricRow {
                label: "Exact recorded links".into(),
                value: exact.to_string(),
            },
            MetricRow {
                label: "Non-exact links".into(),
                value: non_exact.to_string(),
            },
        ])
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfiguredPluginFixture {
    contract_version: u16,
    plugin_id: String,
    capability_id: String,
    source_id: String,
}

fn configured_plugin() -> EvidencePlugin {
    let fixture: ConfiguredPluginFixture =
        serde_json::from_str(CONFIGURED_PLUGIN_JSON).expect("parse configured plugin fixture");
    assert_eq!(fixture.contract_version, EVIDENCE_CONTRACT_VERSION);
    EvidencePlugin {
        plugin_id: ExtensionId::parse(fixture.plugin_id).unwrap(),
        capability_id: ExtensionId::parse(fixture.capability_id).unwrap(),
        source_id: ExtensionId::parse(fixture.source_id).unwrap(),
    }
}

#[test]
fn synthetic_configured_plugin_uses_normal_registration_without_provider_branch() {
    let plugin = configured_plugin();
    let plugin_id = plugin.plugin_id.clone();
    let capability_id = plugin.capability_id.clone();
    let source_id = plugin.source_id.clone();

    let mut kernel = Kernel::new();
    // Negative control: nothing is observed before normal registration.
    let before = kernel.refresh();
    assert!(before.observations.is_empty());
    assert!(before.metrics.is_empty());

    kernel
        .register_plugin(plugin.clone())
        .expect("unfamiliar synthetic plugin registers through the ordinary path");
    assert!(matches!(
        kernel.register_plugin(plugin),
        Err(RegistrationError::DuplicateId(_))
    ));

    // A second arbitrary neutral plugin identity takes the same path with no
    // name-dependent dispatch.
    let alternate = EvidencePlugin {
        plugin_id: ExtensionId::parse("fixture.zeta-evidence-contracts-alt").unwrap(),
        capability_id: ExtensionId::parse("capability.zeta-evidence-alt").unwrap(),
        source_id: ExtensionId::parse("harness.zeta-evidence-alt").unwrap(),
    };
    kernel
        .register_plugin(alternate.clone())
        .expect("alternate neutral synthetic plugin registers identically");

    let snapshot = kernel.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert_eq!(snapshot.observations.len(), 2);
    assert!(
        snapshot
            .observations
            .iter()
            .any(|row| row.harness_id == source_id)
    );
    assert!(
        snapshot
            .observations
            .iter()
            .any(|row| row.harness_id == alternate.source_id)
    );
    for (capability, source) in [
        (&capability_id, &source_id),
        (&alternate.capability_id, &alternate.source_id),
    ] {
        let rows = snapshot
            .metrics
            .get(capability)
            .unwrap_or_else(|| panic!("missing metrics for {}", capability.as_str()));
        let value = |label: &str| {
            rows.iter()
                .find(|row| row.label == label)
                .map(|row| row.value.as_str())
                .unwrap_or_else(|| panic!("missing metric {label}"))
        };
        assert_eq!(
            value("Contract version"),
            EVIDENCE_CONTRACT_VERSION.to_string()
        );
        assert_eq!(value("Exact recorded links"), "0");
        assert_eq!(value("Non-exact links"), "2");
        assert!(
            snapshot
                .observations
                .iter()
                .any(|row| &row.harness_id == source)
        );
    }

    // The fixture names no bundled provider; the host path stayed neutral.
    for bundled in [
        "codex",
        "claude",
        "kiro",
        "opencode",
        "pi",
        "harness.codex",
        "harness.pi",
    ] {
        assert!(!CONFIGURED_PLUGIN_JSON.contains(bundled));
    }
    // Plugin identity remains exactly the configured synthetic ID.
    assert_eq!(plugin_id.as_str(), "fixture.evidence-contracts");
    let serialized = format!("{:?}", snapshot.metrics);
    assert!(!serialized.contains("harness.codex"));
    assert!(!serialized.contains("harness.pi"));
}
