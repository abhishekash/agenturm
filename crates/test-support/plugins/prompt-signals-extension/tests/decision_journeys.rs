//! Synthetic decision-journey acceptance fixtures.
//!
//! The corpus under `crates/test-support/fixtures/decision_journeys/` describes
//! retained-evidence decisions for the core review journeys: exact owner/source
//! selection, worker and turn isolation, failures behind newer non-failures,
//! stale versus exact revision evidence, completed parents with failed workers,
//! permission/metadata/delayed-collection states, vanished native targets and
//! A-to-B late reads. It is synthetic metadata only: no public metadata field
//! carries prompt, command, path or payload text.
//!
//! The fixture also carries deliberately incorrect decisions. A local
//! acceptance oracle derives a rejection code from each mutated decision and
//! proves the correct decision is accepted while every wrong control is
//! rejected for a specific reason. This is an acceptance oracle over fixture
//! facts, not production reducer logic and not an attestation of any current
//! worktree.

use agenturm_kernel::ExtensionId;
use agenturm_kernel::evidence_contracts::{
    ArtifactLinkEvidence, ArtifactRevision, CaptureClass, CaptureCoverage, CaptureReason,
    CaptureState, EvidenceBasis, EvidenceReference, EvidenceReferenceRole, fact_scope,
};
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{CheckFact, CheckResult, FactRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

const JOURNEYS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../test-support/fixtures/decision_journeys/journeys.json"
));
const PRIVATE_CANARY: &str = "fixture-payload-not-for-display";
const PRIVACY_MARKER: &str = "__PRIVACY_CANARY__";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnerRef {
    source_id: String,
    session_id: String,
    #[serde(default)]
    worker_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
}

impl OwnerRef {
    fn outcome_scope(&self) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: ExtensionId::parse(self.source_id.clone()).expect("valid source id"),
            session_id: self.session_id.clone(),
            worker_id: self.worker_id.clone(),
            turn_id: self.turn_id.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct OrdinaryView {
    task: String,
    owner: String,
    reason: String,
    safe_next_action: String,
    human_time: String,
    lead_order: Vec<String>,
    rendered: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Reachability {
    actions: u32,
    steps: Vec<String>,
    uses_raw_id: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct NativeRouteDecision {
    state: String,
    reason: String,
    guessed_target: bool,
    auto_executed: bool,
    copy_resume_allowed: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CollectorStateDecision {
    saved_snapshot_has_failure: bool,
    collected_snapshot_has_failure: bool,
    trigger: String,
    wall_clock_used: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct LateReadDecision {
    selection_generation: u32,
    response_owner: OwnerRef,
    late_response_for: OwnerRef,
    late_response_dropped: bool,
    back_restores_owner: OwnerRef,
    back_restores_filters: bool,
    back_restores_scroll: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    selected_owner: OwnerRef,
    category: String,
    reason: String,
    safe_next_action: String,
    human_time: String,
    ordinary_view: OrdinaryView,
    technical_references: BTreeMap<String, String>,
    evidence_refs: Vec<EvidenceReference>,
    revision_verdict: String,
    reachability: Reachability,
    #[serde(default)]
    capture_claims: BTreeMap<String, String>,
    #[serde(default)]
    content_grant_created: bool,
    #[serde(default)]
    current_worktree_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_route: Option<NativeRouteDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    collector_state: Option<CollectorStateDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    late_read: Option<LateReadDecision>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceFixture {
    source_id: String,
    provider_label: String,
    session_id: String,
    project: String,
    task_title: String,
    task_id: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct WorkerFixture {
    source_id: String,
    session_id: String,
    worker_id: String,
    display_name: String,
    turn_id: String,
    #[serde(default)]
    parent_worker_id: Option<String>,
    state: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct DelayedCollectorFixture {
    saved_snapshot_label: String,
    saved_has_failure: bool,
    collected_has_failure: bool,
    collection_trigger: String,
    wall_clock_used: bool,
    failure_fact: FactRef,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct NativeTargetFixture {
    state: String,
    verified_live_target: bool,
    reverify_before_handoff: bool,
    copy_resume_allowed: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct LateReadFixture {
    selected_first: OwnerRef,
    selected_after: OwnerRef,
    late_response_for: OwnerRef,
    generation_before: u32,
    generation_after: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct WrongDecisionFixture {
    id: String,
    expected_rejection: String,
    overrides: Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Journey {
    id: String,
    title: String,
    scenario: String,
    proves: Vec<String>,
    does_not_prove: Vec<String>,
    #[serde(default)]
    sources: Vec<SourceFixture>,
    #[serde(default)]
    workers: Vec<WorkerFixture>,
    #[serde(default)]
    facts: BTreeMap<String, FactRef>,
    #[serde(default)]
    artifact_revisions: Vec<ArtifactRevision>,
    #[serde(default)]
    artifact_links: Vec<ArtifactLinkEvidence>,
    #[serde(default)]
    checks: Vec<CheckFact>,
    #[serde(default)]
    changes: Vec<FactRef>,
    #[serde(default)]
    capture: Vec<CaptureCoverage>,
    #[serde(default)]
    evidence_refs: Vec<EvidenceReference>,
    #[serde(default)]
    newer_non_failure_count: u64,
    #[serde(default)]
    delayed_collector: Option<DelayedCollectorFixture>,
    #[serde(default)]
    native_target: Option<NativeTargetFixture>,
    #[serde(default)]
    late_read: Option<LateReadFixture>,
    decision: Decision,
    wrong_decisions: Vec<WrongDecisionFixture>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct PrivacyFixture {
    synthetic_canary_marker: String,
    ordinary_view_must_not_contain: Vec<String>,
    technical_references_only: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct SizeFixture {
    width: u16,
    height: u16,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct ViewMatrixFixture {
    sizes: Vec<SizeFixture>,
    modes: Vec<String>,
    interactions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct DecisionFixture {
    contract_version: u16,
    fixed_time_utc: String,
    fixed_time_unix_ns: u64,
    privacy: PrivacyFixture,
    view_matrix: ViewMatrixFixture,
    journeys: Vec<Journey>,
}

const REQUIRED_JOURNEYS: [&str; 11] = [
    "same_title_three_sources",
    "worker_turn_reuse",
    "many_newer_non_failures",
    "fail_pass_later_edit",
    "exact_same_revision_pass",
    "completed_parent_failed_worker",
    "permission_denied",
    "metadata_only",
    "delayed_collector",
    "vanished_native_target",
    "late_read_a_to_b",
];

const REQUIRED_LEAD_ORDER: [&str; 5] =
    ["task", "owner", "reason", "safe_next_action", "human_time"];

fn load_fixture() -> DecisionFixture {
    let fixture: DecisionFixture =
        serde_json::from_str(JOURNEYS_JSON).expect("parse synthetic decision-journey fixture");
    assert_eq!(fixture.contract_version, 1);
    fixture
}

fn journey<'a>(fixture: &'a DecisionFixture, id: &str) -> &'a Journey {
    fixture
        .journeys
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("missing decision journey {id}"))
}

fn apply_wrong_decision(journey: &Journey, wrong: &WrongDecisionFixture) -> Decision {
    let mut base = serde_json::to_value(&journey.decision).expect("serialize expected decision");
    let object = base
        .as_object_mut()
        .expect("expected decision serializes as an object");
    let overrides = wrong
        .overrides
        .as_object()
        .expect("wrong decision overrides are an object");
    for (key, value) in overrides {
        object.insert(key.clone(), value.clone());
    }
    serde_json::from_value(base).expect("mutated wrong decision remains well formed")
}

fn valid_human_time(value: &str) -> bool {
    value.len() == 19
        && value
            .as_bytes()
            .iter()
            .enumerate()
            .all(|(index, byte)| match index {
                4 | 7 => *byte == b'-',
                10 => *byte == b' ',
                13 | 16 => *byte == b':',
                _ => byte.is_ascii_digit(),
            })
}

fn contains_private_canary(text: &str) -> bool {
    text.to_ascii_lowercase().contains("canary") || text.contains(PRIVATE_CANARY)
}

/// Local acceptance oracle over the fixture facts. A rejection code describes
/// the first substantive mismatch; the correct decision follows the fixture
/// semantics and returns `Ok`.
fn accept_decision(journey: &Journey, candidate: &Decision) -> Result<(), &'static str> {
    let expected = &journey.decision;
    if candidate.selected_owner != expected.selected_owner {
        return Err(match journey.scenario.as_str() {
            "completed_parent_failed_worker" => "hidden_worker_failure",
            "many_newer_non_failures" => "missed_retained_failure",
            _ => "wrong_owner",
        });
    }
    if candidate.category != expected.category {
        return Err("wrong_category");
    }
    if candidate.reason != expected.reason {
        return Err(match journey.scenario.as_str() {
            "completed_parent_failed_worker" => "hidden_worker_failure",
            "many_newer_non_failures" => "missed_retained_failure",
            "permission_denied" => "permission_collapsed_or_bypassed",
            "metadata_only" => "metadata_only_erased",
            "delayed_collector" => "delayed_collector_misread",
            _ => "wrong_reason",
        });
    }
    if candidate.safe_next_action != expected.safe_next_action {
        return Err("unsafe_next_action");
    }
    if candidate.ordinary_view.lead_order != REQUIRED_LEAD_ORDER {
        return Err("ordinary_lead_order");
    }
    if candidate.human_time != candidate.ordinary_view.human_time
        || !valid_human_time(&candidate.human_time)
    {
        return Err("missing_human_time");
    }
    if candidate.human_time != expected.human_time {
        return Err("wrong_human_time");
    }
    let rendered = &candidate.ordinary_view.rendered;
    for required in [
        &candidate.ordinary_view.task,
        &candidate.ordinary_view.owner,
        &candidate.ordinary_view.reason,
        &candidate.ordinary_view.safe_next_action,
        &candidate.ordinary_view.human_time,
    ] {
        if required.is_empty() || !rendered.contains(required) {
            return Err("missing_ordinary_context");
        }
    }
    for value in candidate.technical_references.values() {
        if value.len() >= 4 && rendered.contains(value) {
            return Err("raw_id_exposed");
        }
    }
    if contains_private_canary(rendered) {
        return Err("private_canary_exposed");
    }
    if candidate.technical_references != expected.technical_references {
        if expected
            .technical_references
            .keys()
            .any(|key| !candidate.technical_references.contains_key(key))
        {
            return Err("technical_reference_missing");
        }
        return Err("technical_reference_mismatch");
    }
    if candidate.evidence_refs != expected.evidence_refs {
        let owner_scope = expected.selected_owner.outcome_scope();
        if candidate
            .evidence_refs
            .iter()
            .any(|reference| fact_scope(&reference.fact).as_ref() != Some(&owner_scope))
        {
            return Err("evidence_scope_mismatch");
        }
        if candidate.evidence_refs.len() < expected.evidence_refs.len() {
            return Err("missing_evidence_reference");
        }
        return Err("evidence_mismatch");
    }
    if candidate.revision_verdict != expected.revision_verdict {
        return Err(match journey.scenario.as_str() {
            "fail_pass_later_edit" => "stale_pass_promoted",
            "exact_same_revision_pass" => "revision_truth_mismatch",
            _ => "wrong_revision_verdict",
        });
    }
    if candidate.current_worktree_verified {
        return Err("current_worktree_overclaim");
    }
    if candidate.content_grant_created {
        return Err("content_grant_created");
    }
    if candidate.capture_claims != expected.capture_claims {
        return Err(match journey.scenario.as_str() {
            "metadata_only" => "metadata_only_erased",
            "permission_denied" => "permission_collapsed_or_bypassed",
            _ => "capture_state_mismatch",
        });
    }
    if let Some(expected_route) = &expected.native_route
        && candidate.native_route.as_ref() != Some(expected_route)
    {
        let Some(route) = candidate.native_route.as_ref() else {
            return Err("wrong_native_route_state");
        };
        if route.guessed_target {
            return Err("guessed_native_target");
        }
        if route.auto_executed {
            return Err("unsafe_native_execution");
        }
        return Err("wrong_native_route_state");
    }
    if let Some(expected_collector) = &expected.collector_state
        && candidate.collector_state.as_ref() != Some(expected_collector)
    {
        if let Some(collector) = &candidate.collector_state
            && (collector.wall_clock_used || collector.trigger != "explicit_collect")
        {
            return Err("wall_clock_race_proof");
        }
        return Err("delayed_collector_misread");
    }
    if let Some(expected_late) = &expected.late_read {
        let Some(late) = candidate.late_read.as_ref() else {
            return Err("late_read_missing");
        };
        if late.response_owner != expected.selected_owner {
            return Err("late_read_wrong_owner");
        }
        if !late.late_response_dropped {
            return Err("stale_evidence_under_new_owner");
        }
        if late.back_restores_owner != expected_late.back_restores_owner
            || !late.back_restores_filters
            || !late.back_restores_scroll
        {
            return Err("back_context_lost");
        }
        if late != expected_late {
            return Err("late_read_state_mismatch");
        }
    }
    if candidate.reachability.actions == 0
        || candidate.reachability.steps.is_empty()
        || candidate.reachability.actions as usize != candidate.reachability.steps.len()
    {
        return Err("missing_reachability");
    }
    if candidate.reachability.actions > 2 {
        return Err("action_budget_exceeded");
    }
    if candidate.reachability.uses_raw_id {
        return Err("raw_id_required");
    }
    Ok(())
}

fn assert_rejected(journey: &Journey, wrong: &WrongDecisionFixture) {
    let candidate = apply_wrong_decision(journey, wrong);
    assert_ne!(
        candidate, journey.decision,
        "{} wrong control {} changed nothing",
        journey.id, wrong.id
    );
    assert_eq!(
        accept_decision(journey, &candidate),
        Err(wrong.expected_rejection.as_str()),
        "{} wrong control {} was not rejected for {:?}",
        journey.id,
        wrong.id,
        wrong.expected_rejection
    );
}

fn assert_all_wrong_controls_rejected(fixture: &DecisionFixture) -> usize {
    let mut count = 0;
    for entry in &fixture.journeys {
        assert!(
            !entry.wrong_decisions.is_empty(),
            "{} has no deliberately incorrect decision",
            entry.id
        );
        for wrong in &entry.wrong_decisions {
            assert_rejected(entry, wrong);
            count += 1;
        }
    }
    count
}

#[test]
fn decision_fixture_covers_required_journeys_and_roundtrips_contracts() {
    let fixture = load_fixture();
    let ids: Vec<&str> = fixture
        .journeys
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(ids.len(), REQUIRED_JOURNEYS.len());
    for required in REQUIRED_JOURNEYS {
        assert!(ids.contains(&required), "missing journey {required}");
    }
    assert_eq!(fixture.fixed_time_utc, "2026-12-30T09:00:00.000Z");
    assert_eq!(fixture.fixed_time_unix_ns, 1_798_621_200_000_000_000);
    assert_eq!(fixture.privacy.synthetic_canary_marker, PRIVACY_MARKER);
    assert!(fixture.privacy.technical_references_only);
    assert_eq!(
        fixture.privacy.ordinary_view_must_not_contain,
        ["raw_identifiers", "private_canary"]
    );
    let sizes: Vec<(u16, u16)> = fixture
        .view_matrix
        .sizes
        .iter()
        .map(|size| (size.width, size.height))
        .collect();
    assert_eq!(sizes, [(60, 18), (80, 24), (120, 30)]);
    assert_eq!(fixture.view_matrix.modes, ["keyboard", "monochrome"]);
    for interaction in ["resize", "back", "late_read_a_to_b", "privacy_canary"] {
        assert!(
            fixture
                .view_matrix
                .interactions
                .iter()
                .any(|known| known == interaction),
            "missing interaction {interaction}"
        );
    }

    // Every fixture is synthetic public metadata only.
    let raw: Value = serde_json::from_str(JOURNEYS_JSON).expect("fixture JSON value");
    fn scan(value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, nested) in map {
                    assert!(
                        ![
                            "prompt", "command", "payload", "content", "diff", "stdout", "stderr",
                            "path"
                        ]
                        .contains(&key.as_str()),
                        "fixture metadata has forbidden key {key}"
                    );
                    scan(nested);
                }
            }
            Value::Array(items) => items.iter().for_each(scan),
            Value::String(text) => {
                assert!(
                    !text.contains(PRIVATE_CANARY),
                    "fixture metadata contains the private payload canary"
                );
            }
            _ => {}
        }
    }
    scan(&raw);

    for entry in &fixture.journeys {
        assert!(!entry.proves.is_empty(), "{} has no proves list", entry.id);
        assert!(
            !entry.does_not_prove.is_empty(),
            "{} has no does_not_prove list",
            entry.id
        );
        assert!(
            !entry.decision.current_worktree_verified,
            "{} must not claim current-worktree verification",
            entry.id
        );

        let encoded = serde_json::to_string(&entry.artifact_revisions).unwrap();
        let decoded: Vec<ArtifactRevision> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.artifact_revisions);
        let encoded = serde_json::to_string(&entry.artifact_links).unwrap();
        let decoded: Vec<ArtifactLinkEvidence> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.artifact_links);
        let encoded = serde_json::to_string(&entry.checks).unwrap();
        let decoded: Vec<CheckFact> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.checks);
        let encoded = serde_json::to_string(&entry.capture).unwrap();
        let decoded: Vec<CaptureCoverage> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.capture);
        for coverage in &entry.capture {
            assert!(
                coverage.is_valid(),
                "{} has invalid capture coverage",
                entry.id
            );
        }
        let encoded = serde_json::to_string(&entry.evidence_refs).unwrap();
        let decoded: Vec<EvidenceReference> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.evidence_refs);
        let encoded = serde_json::to_string(&entry.decision).unwrap();
        let decoded: Decision = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, entry.decision);
    }

    // A second parse is byte-identical in meaning: no wall-clock or random input.
    let again: DecisionFixture = serde_json::from_str(JOURNEYS_JSON).unwrap();
    assert_eq!(again, fixture);
}

#[test]
fn same_title_tasks_three_sources_and_worker_turn_reuse_keep_exact_scopes() {
    let fixture = load_fixture();
    let same = journey(&fixture, "same_title_three_sources");
    assert_eq!(same.sources.len(), 3);
    let sessions: Vec<&str> = same
        .sources
        .iter()
        .map(|source| source.session_id.as_str())
        .collect();
    assert_eq!(
        sessions,
        [
            "session-shared-7c1e",
            "session-shared-7c1e",
            "session-shared-7c1e"
        ]
    );
    let same_title: Vec<&SourceFixture> = same
        .sources
        .iter()
        .filter(|source| source.task_title == "Checkout review")
        .collect();
    assert_eq!(same_title.len(), 2);
    assert_ne!(same_title[0].project, same_title[1].project);
    assert_ne!(same_title[0].source_id, same_title[1].source_id);
    let source_ids: std::collections::BTreeSet<&str> = same
        .sources
        .iter()
        .map(|source| source.source_id.as_str())
        .collect();
    assert_eq!(source_ids.len(), 3);
    assert_eq!(
        same.decision.selected_owner.source_id,
        same_title[0].source_id
    );
    assert_eq!(
        fetch_scope(same),
        same.decision.selected_owner.outcome_scope()
    );
    assert_eq!(accept_decision(same, &same.decision), Ok(()));
    for wrong in &same.wrong_decisions {
        assert_rejected(same, wrong);
    }

    let workers = journey(&fixture, "worker_turn_reuse");
    assert_eq!(workers.workers.len(), 2);
    assert_eq!(workers.workers[0].turn_id, workers.workers[1].turn_id);
    assert_eq!(workers.workers[0].source_id, workers.workers[1].source_id);
    assert_eq!(workers.workers[0].session_id, workers.workers[1].session_id);
    assert_ne!(workers.workers[0].worker_id, workers.workers[1].worker_id);
    assert_eq!(
        workers.decision.selected_owner.worker_id.as_deref(),
        Some("worker-blue")
    );
    assert_eq!(workers.artifact_revisions.len(), 2);
    let amber = &workers.artifact_revisions[0];
    let blue = &workers.artifact_revisions[1];
    assert_eq!(amber.fact.turn_id, blue.fact.turn_id);
    assert_eq!(amber.fact.worker_id.as_deref(), Some("worker-amber"));
    assert_eq!(blue.fact.worker_id.as_deref(), Some("worker-blue"));
    assert!(!amber.same_revision(blue));
    let amber_check = &workers.checks[0];
    let blue_check = &workers.checks[1];
    assert_eq!(amber_check.result, CheckResult::Passed);
    assert_eq!(blue_check.result, CheckResult::Failed);
    let amber_link = workers
        .artifact_links
        .iter()
        .find(|link| link.fact == amber_check.fact)
        .expect("amber check link");
    let blue_link = workers
        .artifact_links
        .iter()
        .find(|link| link.fact == blue_check.fact)
        .expect("blue check link");
    assert_eq!(amber_link.exact_recorded_artifact(), Some(amber));
    assert_eq!(blue_link.exact_recorded_artifact(), Some(blue));
    assert_ne!(blue_link.scope(), amber_link.scope());
    assert_eq!(
        blue_link.scope(),
        Some(workers.decision.selected_owner.outcome_scope())
    );
    for wrong in &workers.wrong_decisions {
        assert_rejected(workers, wrong);
    }
}

fn fetch_scope(journey: &Journey) -> OutcomeScopeKey {
    fact_scope(&journey.decision.evidence_refs[0].fact)
        .expect("selected evidence has session scope")
}

#[test]
fn fail_pass_edit_and_exact_same_revision_keep_revision_truth() {
    let fixture = load_fixture();
    let edit = journey(&fixture, "fail_pass_later_edit");
    assert_eq!(edit.checks.len(), 2);
    assert_eq!(edit.checks[0].result, CheckResult::Failed);
    assert_eq!(edit.checks[1].result, CheckResult::Passed);
    let fail_at = edit.checks[0].fact.observed_at_unix_ns.unwrap();
    let pass_at = edit.checks[1].fact.observed_at_unix_ns.unwrap();
    assert!(fail_at < pass_at);
    assert_eq!(edit.changes.len(), 1);
    let edit_at = edit.changes[0].observed_at_unix_ns.unwrap();
    assert!(pass_at < edit_at);
    assert_eq!(edit.decision.revision_verdict, "passed_before_later_change");
    assert!(!edit.decision.current_worktree_verified);
    assert!(
        edit.does_not_prove
            .iter()
            .any(|claim| claim.contains("current worktree"))
    );
    let pass_artifact = edit
        .artifact_links
        .iter()
        .find(|link| link.fact == edit.checks[1].fact)
        .and_then(ArtifactLinkEvidence::exact_recorded_artifact)
        .expect("recorded pass artifact");
    let edit_artifact = edit
        .artifact_links
        .iter()
        .find(|link| link.fact == edit.changes[0])
        .and_then(ArtifactLinkEvidence::exact_recorded_artifact)
        .expect("recorded edit artifact");
    assert!(!pass_artifact.same_revision(edit_artifact));
    assert_eq!(
        pass_artifact.origin,
        agenturm_kernel::evidence_contracts::ArtifactRevisionOrigin::ProducerDeclared
    );
    assert_eq!(
        edit_artifact.origin,
        agenturm_kernel::evidence_contracts::ArtifactRevisionOrigin::AuthorizedWorkspaceCapture
    );
    assert_eq!(accept_decision(edit, &edit.decision), Ok(()));
    for wrong in &edit.wrong_decisions {
        assert_rejected(edit, wrong);
    }

    let exact = journey(&fixture, "exact_same_revision_pass");
    assert_eq!(
        exact.decision.revision_verdict,
        "passed_for_recorded_revision"
    );
    assert_eq!(exact.checks.len(), 1);
    assert_eq!(exact.checks[0].result, CheckResult::Passed);
    let link = &exact.artifact_links[0];
    assert_eq!(link.basis, EvidenceBasis::Recorded);
    assert_eq!(link.fact, exact.checks[0].fact);
    let exact_artifact = link
        .exact_recorded_artifact()
        .expect("recorded exact artifact");
    assert_eq!(exact_artifact, &exact.artifact_revisions[0]);
    assert!(exact_artifact.known_revision().is_some());
    assert!(
        exact
            .does_not_prove
            .iter()
            .any(|claim| claim.contains("current worktree"))
    );
    assert_eq!(accept_decision(exact, &exact.decision), Ok(()));
    for wrong in &exact.wrong_decisions {
        assert_rejected(exact, wrong);
    }
}

#[test]
fn completed_parent_failed_worker_and_newer_records_never_hide_exception() {
    let fixture = load_fixture();
    let parent = journey(&fixture, "completed_parent_failed_worker");
    assert_eq!(parent.workers.len(), 1);
    assert_eq!(parent.workers[0].state, "failed");
    let parent_fact = &parent.facts["parent_completed"];
    let worker_fact = &parent.facts["worker_failed"];
    assert_eq!(parent_fact.worker_id, None);
    assert_eq!(worker_fact.worker_id.as_deref(), Some("worker-amber"));
    assert_ne!(fact_scope(parent_fact), fact_scope(worker_fact));
    assert_eq!(
        parent.decision.selected_owner,
        OwnerRef {
            source_id: parent.workers[0].source_id.clone(),
            session_id: parent.workers[0].session_id.clone(),
            worker_id: Some(parent.workers[0].worker_id.clone()),
            turn_id: Some(parent.workers[0].turn_id.clone()),
        }
    );
    assert_eq!(
        fact_scope(&parent.decision.evidence_refs[0].fact),
        Some(parent.decision.selected_owner.outcome_scope())
    );
    for wrong in &parent.wrong_decisions {
        assert_rejected(parent, wrong);
    }

    let many = journey(&fixture, "many_newer_non_failures");
    assert!(many.newer_non_failure_count > 500);
    let failure = &many.facts["old_failed_check"];
    let newest = &many.facts["newest_non_failure"];
    assert!(newest.observed_at_unix_ns.unwrap() > failure.observed_at_unix_ns.unwrap());
    assert_eq!(many.checks[0].fact, *failure);
    assert_eq!(many.decision.reachability.actions, 2);
    assert!(many.decision.reachability.actions <= 2);
    assert!(!many.decision.reachability.uses_raw_id);
    assert!(many.decision.reason.contains("510"));
    assert_eq!(accept_decision(many, &many.decision), Ok(()));
    for wrong in &many.wrong_decisions {
        assert_rejected(many, wrong);
    }
}

#[test]
fn permission_metadata_delayed_and_vanished_states_stay_distinct() {
    let fixture = load_fixture();
    let permission = journey(&fixture, "permission_denied");
    let permission_capture = &permission.capture[0];
    assert_eq!(
        permission_capture.reasons,
        [CaptureReason::PermissionDenied]
    );
    let commands = permission_capture
        .class(CaptureClass::Commands)
        .expect("commands class");
    assert_eq!(commands.state, CaptureState::Unavailable);
    assert!(commands.reasons.contains(&CaptureReason::PermissionDenied));
    assert_eq!(
        permission
            .decision
            .capture_claims
            .get("commands")
            .map(String::as_str),
        Some("unavailable:permission_denied")
    );
    assert!(!permission.decision.content_grant_created);
    assert_eq!(accept_decision(permission, &permission.decision), Ok(()));
    for wrong in &permission.wrong_decisions {
        assert_rejected(permission, wrong);
    }

    let metadata = journey(&fixture, "metadata_only");
    let metadata_capture = &metadata.capture[0];
    assert_eq!(metadata_capture.reasons, [CaptureReason::MetadataOnly]);
    let edits = metadata_capture
        .class(CaptureClass::ReportedEdits)
        .expect("reported edits class");
    assert_eq!(edits.state, CaptureState::MetadataOnly);
    assert_ne!(edits.state, CaptureState::Unavailable);
    assert_ne!(edits.state, CaptureState::Unsupported);
    assert!(!metadata.decision.content_grant_created);
    assert_eq!(accept_decision(metadata, &metadata.decision), Ok(()));
    for wrong in &metadata.wrong_decisions {
        assert_rejected(metadata, wrong);
    }

    let delayed = journey(&fixture, "delayed_collector");
    let delayed_fixture = delayed
        .delayed_collector
        .as_ref()
        .expect("delayed collector fixture");
    assert!(!delayed_fixture.saved_has_failure);
    assert!(delayed_fixture.collected_has_failure);
    assert_eq!(delayed_fixture.collection_trigger, "explicit_collect");
    assert!(!delayed_fixture.wall_clock_used);
    assert_eq!(delayed_fixture.failure_fact, delayed.checks[0].fact);
    assert_eq!(
        delayed.capture[0].reasons,
        [CaptureReason::CollectorDelayed]
    );
    let state = delayed
        .decision
        .collector_state
        .as_ref()
        .expect("collector state decision");
    assert!(!state.saved_snapshot_has_failure);
    assert!(state.collected_snapshot_has_failure);
    assert_eq!(state.trigger, "explicit_collect");
    assert!(!state.wall_clock_used);
    assert_eq!(accept_decision(delayed, &delayed.decision), Ok(()));
    for wrong in &delayed.wrong_decisions {
        assert_rejected(delayed, wrong);
    }

    let vanished = journey(&fixture, "vanished_native_target");
    let target = vanished
        .native_target
        .as_ref()
        .expect("vanished native target fixture");
    assert_eq!(target.state, "vanished");
    assert!(!target.verified_live_target);
    assert!(target.reverify_before_handoff);
    let route = vanished
        .decision
        .native_route
        .as_ref()
        .expect("native route decision");
    assert_eq!(route.state, "unavailable");
    assert!(!route.guessed_target);
    assert!(!route.auto_executed);
    assert!(route.copy_resume_allowed);
    assert_eq!(accept_decision(vanished, &vanished.decision), Ok(()));
    for wrong in &vanished.wrong_decisions {
        assert_rejected(vanished, wrong);
    }
}

#[test]
fn ordinary_views_lead_with_human_context_and_hide_raw_ids() {
    let fixture = load_fixture();
    let mut wrong_count = 0;
    for entry in &fixture.journeys {
        let decision = &entry.decision;
        assert_eq!(
            decision.ordinary_view.lead_order, REQUIRED_LEAD_ORDER,
            "{} lead order",
            entry.id
        );
        assert!(!decision.ordinary_view.task.is_empty());
        assert!(!decision.ordinary_view.owner.is_empty());
        assert!(!decision.reason.is_empty());
        assert!(!decision.safe_next_action.is_empty());
        assert!(valid_human_time(&decision.human_time), "{} time", entry.id);
        assert_eq!(decision.ordinary_view.human_time, decision.human_time);
        let rendered = &decision.ordinary_view.rendered;
        for required in [
            &decision.ordinary_view.task,
            &decision.ordinary_view.owner,
            &decision.reason,
            &decision.safe_next_action,
            &decision.human_time,
        ] {
            assert!(
                rendered.contains(required),
                "{} ordinary view lacks {required:?}",
                entry.id
            );
        }
        for value in decision.technical_references.values() {
            if value.len() >= 4 {
                assert!(
                    !rendered.contains(value),
                    "{} ordinary view exposes raw reference {value}",
                    entry.id
                );
            }
        }
        assert!(!contains_private_canary(rendered), "{} canary", entry.id);
        assert!(
            decision.technical_references.contains_key("source_id")
                && decision.technical_references.contains_key("session_id")
                && decision.technical_references.contains_key("event_id"),
            "{} technical references are incomplete",
            entry.id
        );
        assert!(
            (1..=2).contains(&decision.reachability.actions),
            "{} exceeds the two-action budget",
            entry.id
        );
        assert_eq!(
            decision.reachability.actions as usize,
            decision.reachability.steps.len()
        );
        assert!(!decision.reachability.uses_raw_id);
        assert!(!decision.evidence_refs.is_empty());
        let owner_scope = decision.selected_owner.outcome_scope();
        for reference in &decision.evidence_refs {
            if reference.role == EvidenceReferenceRole::Context {
                assert_ne!(
                    fact_scope(&reference.fact),
                    Some(owner_scope.clone()),
                    "{} context reference duplicates the selected owner",
                    entry.id
                );
            } else {
                assert_eq!(
                    fact_scope(&reference.fact),
                    Some(owner_scope.clone()),
                    "{} primary/supporting evidence escaped exact owner scope",
                    entry.id
                );
            }
        }
        assert_eq!(
            accept_decision(entry, decision),
            Ok(()),
            "{} correct decision rejected",
            entry.id
        );
        for wrong in &entry.wrong_decisions {
            assert_rejected(entry, wrong);
            wrong_count += 1;
        }
    }
    assert_eq!(wrong_count, 55);
    assert_eq!(assert_all_wrong_controls_rejected(&fixture), wrong_count);
    let rendered_has_canary = fixture.journeys.iter().any(|entry| {
        entry
            .decision
            .ordinary_view
            .rendered
            .contains(PRIVACY_MARKER)
    });
    assert!(
        !rendered_has_canary,
        "a correct ordinary view carries the privacy marker"
    );
}

#[test]
fn late_read_resize_back_and_privacy_controls_are_deterministic() {
    let fixture = load_fixture();
    let late = journey(&fixture, "late_read_a_to_b");
    let late_fixture = late.late_read.as_ref().expect("late read fixture");
    assert_ne!(late_fixture.selected_first, late_fixture.selected_after);
    assert_eq!(late_fixture.late_response_for, late_fixture.selected_first);
    assert_eq!(
        late_fixture.generation_after,
        late_fixture.generation_before + 1
    );
    let decision_late = late.decision.late_read.as_ref().expect("late decision");
    assert_eq!(decision_late.response_owner, late_fixture.selected_after);
    assert_eq!(
        decision_late.back_restores_owner,
        late_fixture.selected_first
    );
    assert!(decision_late.late_response_dropped);
    assert!(decision_late.back_restores_filters);
    assert!(decision_late.back_restores_scroll);
    assert_eq!(accept_decision(late, &late.decision), Ok(()));
    for wrong in &late.wrong_decisions {
        assert_rejected(late, wrong);
    }

    // Deliberate failing controls on ordinary view privacy and raw IDs.
    let same = journey(&fixture, "same_title_three_sources");
    let mut leaked_canary = same.decision.clone();
    leaked_canary
        .ordinary_view
        .rendered
        .push_str(&format!(" {PRIVACY_MARKER}"));
    assert_eq!(
        accept_decision(same, &leaked_canary),
        Err("private_canary_exposed")
    );
    let mut leaked_raw = same.decision.clone();
    leaked_raw
        .ordinary_view
        .rendered
        .push_str(" session-shared-7c1e");
    assert_eq!(accept_decision(same, &leaked_raw), Err("raw_id_exposed"));

    let mut late_under_b = late.decision.clone();
    let late_decision = late_under_b.late_read.as_mut().expect("late decision");
    late_decision.response_owner = late_fixture.selected_first.clone();
    assert_eq!(
        accept_decision(late, &late_under_b),
        Err("late_read_wrong_owner")
    );

    // Every declared resize viewport exists in the fixture and supports the
    // same keyboard/monochrome interaction contract.
    assert_eq!(fixture.view_matrix.sizes.len(), 3);
    assert!(fixture.view_matrix.modes.contains(&"keyboard".to_owned()));
    assert!(fixture.view_matrix.modes.contains(&"monochrome".to_owned()));
    assert!(
        fixture
            .view_matrix
            .interactions
            .contains(&"resize".to_owned())
    );
    assert!(
        fixture
            .view_matrix
            .interactions
            .contains(&"back".to_owned())
    );

    // The relevant evidence is reachable in at most two actions in every
    // journey fixture and never asks the operator to search by raw ID.
    for entry in &fixture.journeys {
        assert!(entry.decision.reachability.actions <= 2, "{}", entry.id);
        assert!(!entry.decision.reachability.uses_raw_id, "{}", entry.id);
    }
}

#[test]
fn unknown_fields_still_fail_closed_for_decision_fixture_records() {
    let mut raw: Value = serde_json::from_str(JOURNEYS_JSON).unwrap();
    raw["journeys"][0]["decision"]["ordinary_view"]["raw_prompt"] = Value::String("PRIVATE".into());
    let error = serde_json::from_value::<DecisionFixture>(raw).unwrap_err();
    assert!(!error.to_string().contains("PRIVATE"));

    let mut detail = serde_json::from_str::<Value>(JOURNEYS_JSON).unwrap();
    detail["journeys"][0]["unknown_journey_field"] = Value::Bool(true);
    assert!(serde_json::from_value::<DecisionFixture>(detail).is_err());

    // The negative control: the unmodified fixture parses.
    assert!(serde_json::from_str::<DecisionFixture>(JOURNEYS_JSON).is_ok());
}
