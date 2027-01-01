use super::*;
use crate::AgenturmApp;
use crate::capability_report::report_with_configured;
use crate::discovery::DiscoveryCoverage;
use crate::session_evidence::capture_quality::{
    CaptureDiagnostics, CaptureMetricCoverage, CapturePercent, CapturePercentBasis,
    CaptureQualityBounds, CaptureQualityMetric, CaptureQualityReport, CaptureSourceDiagnostics,
    SourceClassDiagnostic,
};
use agenturm_kernel::evidence_contracts::{
    CaptureClass, CaptureCoverage, CaptureReason, CaptureState,
};
use agenturm_kernel::work_summary::SummaryValue;
use agenturm_kernel::{
    BackfillPhase, BackfillProgress, BackfillState, ExtensionFailure, ExtensionStage, Harness,
    Observation, ObservationIdentity, ObservationKind, ObservationScope, RawObservation, Snapshot,
};
use agenturm_protocol::capability_report::{
    CapabilityDimension, CapabilityReport, ProviderCapabilityDescriptor, ProviderOrigin,
    QualificationProvenance,
};
use serde::Deserialize;

const SOURCE: &str = "harness.synthetic-diagnostics";
const OTHER_SOURCE: &str = "harness.synthetic-diagnostics-other";
const UNKNOWN_SOURCE: &str = "harness.synthetic-diagnostics-unknown";
const SESSION: &str = "session-synthetic";
const WORKER: &str = "worker-synthetic";
const TURN: &str = "turn-synthetic";
const CAPTURE_CLASSES: [CaptureClass; 6] = [
    CaptureClass::Prompts,
    CaptureClass::Commands,
    CaptureClass::Checks,
    CaptureClass::ReportedEdits,
    CaptureClass::DelegatedWorkerLinks,
    CaptureClass::RevisionLinks,
];
const JOURNEYS_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/decision_journeys/journeys.json"
));
const CONFIGURED_PROVIDER_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/test-support/fixtures/capability_report/configured_provider.json"
));

fn source(value: &str) -> ExtensionId {
    ExtensionId::parse(value).expect("synthetic source id")
}

fn supported_all(source_id: &str) -> CaptureSourceDiagnostics {
    let mut diagnostics = CaptureSourceDiagnostics::new(source(source_id));
    for class in CAPTURE_CLASSES {
        diagnostics = diagnostics.with_class(class, SourceClassDiagnostic::supported());
    }
    diagnostics
}

fn single_source(diagnostics: CaptureSourceDiagnostics) -> CaptureDiagnostics {
    CaptureDiagnostics {
        sources: vec![diagnostics],
        ..Default::default()
    }
}

fn snapshot(observations: Vec<Observation>) -> Snapshot {
    Snapshot {
        observations,
        history_snapshot_id: ReadSnapshot::from(11),
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn session_row(
    source_id: &str,
    event_id: &str,
    revision: u32,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    at: u64,
    kind: ObservationKind,
) -> Observation {
    Observation {
        harness_id: source(source_id),
        event_id: event_id.into(),
        revision,
        identity: ObservationIdentity {
            scope: ObservationScope::Session,
            session_id: Some(session_id.into()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: None,
        },
        observed_at_unix_ns: at,
        kind,
    }
}

fn check(source_id: &str, event_id: &str, at: u64) -> Observation {
    session_row(
        source_id,
        event_id,
        0,
        SESSION,
        Some(WORKER),
        Some(TURN),
        at,
        ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    )
}

#[derive(Deserialize)]
struct JourneyCorpus {
    journeys: Vec<JourneyRecord>,
}

#[derive(Deserialize)]
struct JourneyRecord {
    id: String,
    #[serde(default)]
    capture: Vec<CaptureCoverage>,
}

fn fixture_coverage(id: &str) -> CaptureCoverage {
    let corpus: JourneyCorpus =
        serde_json::from_str(JOURNEYS_JSON).expect("parse ER-06 decision-journey fixture");
    corpus
        .journeys
        .into_iter()
        .find(|journey| journey.id == id)
        .unwrap_or_else(|| panic!("missing ER-06 journey {id}"))
        .capture
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing capture coverage for {id}"))
}

/// Wrap an ER-06 fixture `CaptureCoverage` into the ER-03 report shape so the
/// presenter consumes the exact fixture state through the same public path.
fn fixture_report(coverage: CaptureCoverage) -> CaptureQualityReport {
    let page_truncated = coverage.evidence.page_truncated;
    let collection_truncated = coverage.evidence.collection_truncated;
    let evidence_state = coverage.evidence.state;
    let scope_state = coverage.state;
    let coverage_reasons = coverage.reasons.clone();
    let metrics = coverage
        .classes
        .iter()
        .map(|class| {
            let percent = match class.state {
                CaptureState::Captured | CaptureState::Partial => {
                    let numerator = match &class.observed {
                        SummaryValue::Known(value) | SummaryValue::Partial(value) => Some(*value),
                        _ => None,
                    };
                    let denominator = match &class.expected {
                        SummaryValue::Known(value) => Some(*value),
                        _ => None,
                    };
                    match (numerator, denominator) {
                        (Some(numerator), Some(denominator)) if denominator > 0 => {
                            Some(CapturePercent {
                                value: ((u128::from(numerator) * 100) / u128::from(denominator))
                                    .min(100) as u8,
                                numerator,
                                denominator,
                                basis: if page_truncated || collection_truncated {
                                    CapturePercentBasis::LoadedPageBoundedScan
                                } else {
                                    CapturePercentBasis::ReportedScopeTotal
                                },
                            })
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            CaptureQualityMetric {
                scope: coverage.scope.clone(),
                class: class.class,
                state: class.state,
                observed: class.observed.clone(),
                expected: class.expected.clone(),
                reasons: class.reasons.clone(),
                coverage: CaptureMetricCoverage {
                    scope_state,
                    evidence_state,
                    page_truncated,
                    collection_truncated,
                    coverage_reasons: coverage_reasons.clone(),
                },
                percent,
            }
        })
        .collect();
    let bounds = CaptureQualityBounds {
        snapshot_id: coverage.scope.snapshot_id.unwrap_or_default(),
        observations_loaded: 1,
        observations_scanned: 1,
        superseded_observations: 0,
        page_truncated,
        collection_truncated,
        sources_seen: 0,
        sources_scanned: 0,
        sources_truncated: false,
        run_scopes_seen: 1,
        run_scopes_scanned: 1,
        run_scopes_truncated: false,
        max_run_scopes: 64,
        discovery: None,
        retained_observations: coverage.evidence.retained_observations,
        receipt_sequence: coverage.evidence.receipt_sequence,
    };
    CaptureQualityReport {
        sources: Vec::new(),
        runs: vec![coverage],
        metrics,
        bounds,
    }
}

fn present_fixture(id: &str) -> CaptureDiagnosticsReport {
    let quality = fixture_report(fixture_coverage(id));
    present_capture_diagnostics(&quality, None, &BTreeMap::new())
}

fn class(scope: &CaptureScopeDiagnostics, class: CaptureClass) -> &CaptureClassDiagnostics {
    scope
        .classes
        .iter()
        .find(|entry| entry.class == class)
        .unwrap_or_else(|| panic!("missing class {class:?}"))
}

fn condition(
    scope: &CaptureScopeDiagnostics,
    kind: DiagnosticsConditionKind,
) -> &DiagnosticsCondition {
    scope
        .conditions
        .iter()
        .find(|entry| entry.kind == kind)
        .unwrap_or_else(|| panic!("missing condition {kind:?}"))
}

fn assert_safe_actions(report: &CaptureDiagnosticsReport) {
    for scope in report.sources.iter().chain(&report.runs) {
        for entry in &scope.conditions {
            assert_eq!(entry.next_action, entry.kind.safe_next_action());
            let lower = entry.next_action.to_ascii_lowercase();
            for unsafe_action in [
                "grant access automatically",
                "automatically grant",
                "enable capture",
                "auto-approve",
            ] {
                assert!(
                    !lower.contains(unsafe_action),
                    "unsafe synthetic action: {}",
                    entry.next_action
                );
            }
        }
    }
    assert!(!report.side_effects.capture_enabled);
    assert!(!report.side_effects.collection_started);
    assert!(!report.side_effects.content_grant_created_or_widened);
    assert!(!report.live_parity_claimed);
}

/// Local acceptance oracle for rendered diagnostics. Deliberately incorrect
/// reports or text controls are rejected with a specific reason.
fn validate_diagnostics(
    report: &CaptureDiagnosticsReport,
    text: &str,
    private_canary: &str,
) -> Result<(), &'static str> {
    if report.global_history_complete || report.live_parity_claimed {
        return Err("global_or_live_overclaim");
    }
    if report.side_effects.capture_enabled
        || report.side_effects.collection_started
        || report.side_effects.content_grant_created_or_widened
    {
        return Err("side_effect_claim");
    }
    if !report.metadata_only {
        return Err("not_metadata_only");
    }
    let lower = text.to_ascii_lowercase();
    for forbidden in [
        "all sources healthy",
        "sources healthy",
        "global health: ok",
        "all clear",
    ] {
        if lower.contains(forbidden) {
            return Err("global_health_claim");
        }
    }
    for forbidden in [
        "no events occurred",
        "no missing events",
        "nothing was missed",
    ] {
        if lower.contains(forbidden) {
            return Err("missing_event_inference");
        }
    }
    if !private_canary.is_empty() && text.contains(private_canary) {
        return Err("private_content");
    }
    for scope in report.sources.iter().chain(&report.runs) {
        for entry in &scope.conditions {
            if entry.next_action.is_empty() || entry.next_action != entry.kind.safe_next_action() {
                return Err("missing_next_action");
            }
            let lower_action = entry.next_action.to_ascii_lowercase();
            for unsafe_action in [
                "grant access automatically",
                "automatically grant",
                "enable capture",
                "auto-approve",
            ] {
                if lower_action.contains(unsafe_action) {
                    return Err("unsafe_next_action");
                }
            }
        }
        for entry in &scope.classes {
            if let Some(percent) = &entry.percent {
                if percent.denominator == 0 || percent.numerator > percent.denominator {
                    return Err("unbounded_denominator");
                }
                if !percent.label.contains(&percent.numerator.to_string())
                    || !percent.label.contains(&percent.denominator.to_string())
                {
                    return Err("hidden_denominator");
                }
            }
        }
    }
    Ok(())
}

#[test]
fn er06_permission_metadata_and_delayed_states_stay_distinct() {
    let permission = present_fixture("permission_denied");
    let run = &permission.runs[0];
    let denied = condition(run, DiagnosticsConditionKind::PermissionDenied);
    assert_eq!(denied.affected_classes, [CaptureClass::Commands]);
    assert!(denied.detail.contains("not missing evidence"));
    let commands = class(run, CaptureClass::Commands);
    assert_eq!(commands.state, CaptureState::Unavailable);
    assert_eq!(commands.observed, SummaryValue::Unknown);
    assert!(!matches!(commands.observed, SummaryValue::Known(0)));
    assert!(commands.reasons.contains(&CaptureReason::PermissionDenied));
    assert!(commands.percent.is_none());
    assert!(
        !run.classes
            .iter()
            .any(|entry| entry.state == CaptureState::MetadataOnly)
    );
    let permission_text = permission.render_text();
    assert!(
        permission_text.contains("saved history"),
        "{permission_text}"
    );
    assert!(
        permission_text.contains("Permission denied"),
        "{permission_text}"
    );
    assert!(
        permission_text.contains("existing content grant controls"),
        "{permission_text}"
    );
    assert!(
        permission_text.contains("Commands: unavailable"),
        "{permission_text}"
    );
    assert_safe_actions(&permission);

    let metadata = present_fixture("metadata_only");
    let run = &metadata.runs[0];
    assert_eq!(
        run.conditions
            .iter()
            .map(|entry| entry.kind)
            .collect::<Vec<_>>(),
        [
            DiagnosticsConditionKind::SavedHistory,
            DiagnosticsConditionKind::MetadataOnly
        ]
    );
    let metadata_only = condition(run, DiagnosticsConditionKind::MetadataOnly);
    assert_eq!(
        metadata_only.affected_classes,
        [CaptureClass::ReportedEdits]
    );
    let edits = class(run, CaptureClass::ReportedEdits);
    assert_eq!(edits.state, CaptureState::MetadataOnly);
    assert_eq!(edits.observed, SummaryValue::NotApplicable);
    assert_eq!(edits.expected, SummaryValue::NotApplicable);
    assert_eq!(edits.reasons, [CaptureReason::MetadataOnly]);
    assert!(edits.percent.is_none());
    let metadata_text = metadata.render_text();
    assert!(
        metadata_text.contains("Metadata-only evidence"),
        "{metadata_text}"
    );
    assert!(
        metadata_text.contains("Reported edits: metadata-only"),
        "{metadata_text}"
    );
    assert!(
        metadata_text.contains("Check the owning agent or configured exporter for raw output"),
        "{metadata_text}"
    );
    assert!(
        !run.conditions.iter().any(|entry| matches!(
            entry.kind,
            DiagnosticsConditionKind::UnsupportedClass | DiagnosticsConditionKind::SourceError
        )),
        "metadata-only must not collapse into unavailable or unsupported"
    );
    assert_safe_actions(&metadata);

    let delayed = present_fixture("delayed_collector");
    let run = &delayed.runs[0];
    assert_eq!(run.conditions.len(), 1);
    let delayed_condition = condition(run, DiagnosticsConditionKind::DelayedCollection);
    assert_eq!(delayed_condition.affected_classes, [CaptureClass::Prompts]);
    assert!(run.freshness.collection_delayed);
    assert_eq!(run.freshness.basis, FreshnessBasis::SavedHistory);
    assert!(run.freshness.label().contains("collector delayed"));
    let prompts = class(run, CaptureClass::Prompts);
    assert_eq!(prompts.state, CaptureState::Unknown);
    assert_eq!(prompts.observed, SummaryValue::Unknown);
    assert!(!matches!(prompts.observed, SummaryValue::Known(0)));
    assert!(prompts.reasons.contains(&CaptureReason::CollectorDelayed));
    assert!(prompts.percent.is_none());
    let delayed_text = delayed.render_text();
    assert!(
        delayed_text.contains("Delayed collection"),
        "{delayed_text}"
    );
    assert!(delayed_text.contains("collector delayed"), "{delayed_text}");
    assert!(
        delayed_text.contains("explicit collection"),
        "{delayed_text}"
    );
    assert!(
        delayed_text.contains("saved snapshot stays unchanged"),
        "{delayed_text}"
    );
    assert!(
        !run.conditions
            .iter()
            .any(|entry| entry.kind == DiagnosticsConditionKind::SourceError)
    );
    assert_safe_actions(&delayed);

    let bounded = present_fixture("many_newer_non_failures");
    let run = &bounded.runs[0];
    let saved = condition(run, DiagnosticsConditionKind::SavedHistory);
    assert_eq!(saved.affected_classes, [CaptureClass::Prompts]);
    let checks = class(run, CaptureClass::Checks);
    assert_eq!(checks.state, CaptureState::Captured);
    let percent = checks.percent.as_ref().expect("bounded denominator");
    assert_eq!(percent.numerator, 1);
    assert_eq!(percent.denominator, 1);
    assert_eq!(percent.basis, DenominatorBasis::LoadedPageBoundedScan);
    let bounded_text = bounded.render_text();
    assert!(
        bounded_text.contains("100% of loaded page (bounded scan) (1/1)"),
        "{bounded_text}"
    );
    assert!(
        bounded_text.contains("earlier observations omitted"),
        "{bounded_text}"
    );
    assert!(!bounded.global_history_complete);
    assert_safe_actions(&bounded);
}

#[test]
fn backfill_source_error_unsupported_and_bounded_counts_are_explicit() {
    let mut fixture_snapshot = snapshot(vec![
        check(SOURCE, "check-a", 10),
        check(OTHER_SOURCE, "check-b1", 10),
        check(OTHER_SOURCE, "check-b2", 11),
    ]);
    fixture_snapshot.failures.push(ExtensionFailure {
        extension_id: source(SOURCE),
        stage: ExtensionStage::AdmissionPoll,
        message: "PRIVATE_SOURCE_FAILURE_SENTINEL /home/operator/secret".into(),
    });
    fixture_snapshot.backfill.insert(
        source(OTHER_SOURCE),
        BackfillProgress {
            state: BackfillState::Running,
            phase: Some(BackfillPhase::Messages),
            selected_sessions: 10,
        },
    );
    let diagnostics = CaptureDiagnostics {
        sources: vec![
            supported_all(SOURCE),
            supported_all(OTHER_SOURCE)
                .with_class(CaptureClass::Commands, SourceClassDiagnostic::unsupported())
                .with_class(
                    CaptureClass::Checks,
                    SourceClassDiagnostic::supported().with_expected(4),
                )
                .with_class(
                    CaptureClass::RevisionLinks,
                    SourceClassDiagnostic::unavailable(),
                ),
        ],
        discovery: Some(DiscoveryCoverage {
            selected: 2,
            eligible: 5,
            outside_window: 3,
            outside_cap: 1,
            ..Default::default()
        }),
        retained_observations: Some(12),
        receipt_sequence: Some(4),
        ..Default::default()
    };
    let report = capture_diagnostics(&fixture_snapshot, &diagnostics, None, &BTreeMap::new());
    assert_eq!(report.sources.len(), 2);
    let error_source = &report.sources[0];
    let error = condition(error_source, DiagnosticsConditionKind::SourceError);
    assert!(error_source.freshness.source_error);
    assert!(error.detail.contains("source read failed"));
    assert!(error.next_action.contains("agenturm doctor"));
    assert_safe_actions(&report);

    let limited_source = &report.sources[1];
    let backfill = condition(limited_source, DiagnosticsConditionKind::BackfillCap);
    assert!(
        backfill.detail.contains("3 outside 48h window"),
        "{}",
        backfill.detail
    );
    assert!(
        backfill.detail.contains("1 outside session cap"),
        "{}",
        backfill.detail
    );
    assert!(limited_source.freshness.backfill_limited);
    assert!(
        limited_source
            .freshness
            .label()
            .contains("backfill cap applied")
    );
    let unsupported = condition(limited_source, DiagnosticsConditionKind::UnsupportedClass);
    assert_eq!(unsupported.affected_classes, [CaptureClass::Commands]);
    let commands = class(limited_source, CaptureClass::Commands);
    assert_eq!(commands.state, CaptureState::Unsupported);
    assert_eq!(commands.observed, SummaryValue::NotApplicable);
    assert_eq!(commands.expected, SummaryValue::NotApplicable);
    assert!(commands.percent.is_none());
    let revision = condition(
        limited_source,
        DiagnosticsConditionKind::UnsupportedRevisionLinkage,
    );
    assert_eq!(revision.affected_classes, [CaptureClass::RevisionLinks]);
    let revision_class = class(limited_source, CaptureClass::RevisionLinks);
    assert_eq!(revision_class.state, CaptureState::Unavailable);
    assert!(revision_class.percent.is_none());
    let checks = class(limited_source, CaptureClass::Checks);
    assert_eq!(checks.state, CaptureState::Partial);
    let checks_percent = checks.percent.as_ref().expect("bounded percent");
    assert_eq!(checks_percent.numerator, 2);
    assert_eq!(checks_percent.denominator, 4);
    assert_eq!(checks_percent.value, 50);
    assert_eq!(
        checks_percent.basis,
        DenominatorBasis::LoadedPageBoundedScan
    );

    let bounds = &report.bounds;
    assert_eq!(bounds.observations_loaded, 3);
    assert_eq!(bounds.observations_scanned, 3);
    assert_eq!(bounds.retained_observations, Some(12));
    assert_eq!(bounds.receipt_sequence, Some(4));
    assert_eq!(bounds.discovery.unwrap().outside_window, 3);
    let text = report.render_text();
    assert!(
        text.contains("50% of loaded page (bounded scan) (2/4)"),
        "{text}"
    );
    assert!(
        text.contains("3 outside 48h window · 1 outside session cap"),
        "{text}"
    );
    assert!(text.contains("observed not applicable"), "{text}");
    assert!(text.contains("not zero and not missing"), "{text}");
    assert!(
        text.contains("source read failed · saved history remains readable"),
        "{text}"
    );
    assert!(!text.contains("PRIVATE_SOURCE_FAILURE_SENTINEL"));
    assert!(!text.contains("/home/operator/secret"));
    let json = report.to_json_pretty().expect("render diagnostics JSON");
    assert!(!json.contains("PRIVATE_SOURCE_FAILURE_SENTINEL"));
    assert!(!json.contains("/home/operator/secret"));
}

#[test]
fn no_global_healthy_claim_and_no_missing_event_inference() {
    let clean_snapshot = snapshot(vec![check(SOURCE, "check-clean", 10)]);
    let clean = capture_diagnostics(
        &clean_snapshot,
        &single_source(supported_all(SOURCE)),
        None,
        &BTreeMap::new(),
    );
    assert!(!clean.global_history_complete);
    assert!(!clean.live_parity_claimed);
    assert!(!clean.side_effects.capture_enabled);
    assert!(!clean.side_effects.content_grant_created_or_widened);
    let clean_text = clean.render_text();
    assert!(!clean_text.contains("healthy"), "{clean_text}");
    assert!(
        clean_text.contains("no global health or complete-history claim"),
        "{clean_text}"
    );
    assert!(
        clean_text.contains("bounded scope does not claim global history"),
        "{clean_text}"
    );

    let mixed_snapshot = snapshot(vec![
        check(SOURCE, "check-clean", 10),
        check(OTHER_SOURCE, "check-limited", 10),
    ]);
    let mixed = capture_diagnostics(
        &mixed_snapshot,
        &CaptureDiagnostics {
            sources: vec![
                supported_all(SOURCE),
                supported_all(OTHER_SOURCE).permission_denied(),
            ],
            ..Default::default()
        },
        None,
        &BTreeMap::new(),
    );
    assert_eq!(mixed.sources.len(), 2);
    assert_eq!(mixed.summary.sources_with_conditions, 1);
    let mixed_text = mixed.render_text();
    assert!(mixed_text.contains(SOURCE), "{mixed_text}");
    assert!(mixed_text.contains(OTHER_SOURCE), "{mixed_text}");
    assert!(mixed_text.contains("Permission denied"), "{mixed_text}");
    assert!(!mixed_text.contains("healthy"), "{mixed_text}");
    assert_eq!(
        validate_diagnostics(&mixed, &mixed_text, "__PRIVACY_CANARY__"),
        Ok(())
    );

    let unknown_snapshot = snapshot(vec![check(UNKNOWN_SOURCE, "check-unknown", 10)]);
    let unknown = capture_diagnostics(
        &unknown_snapshot,
        &CaptureDiagnostics {
            sources: vec![CaptureSourceDiagnostics::new(source(UNKNOWN_SOURCE))],
            ..Default::default()
        },
        None,
        &BTreeMap::new(),
    );
    let unknown_source = &unknown.sources[0];
    let prompts = class(unknown_source, CaptureClass::Prompts);
    assert_eq!(prompts.state, CaptureState::Unknown);
    assert_eq!(prompts.observed, SummaryValue::Unknown);
    assert!(!matches!(prompts.observed, SummaryValue::Known(0)));
    assert!(prompts.percent.is_none());
    let unknown_condition = condition(unknown_source, DiagnosticsConditionKind::UnknownCoverage);
    assert!(
        unknown_condition
            .detail
            .contains("absence on this page does not show an event never occurred")
    );
    let unknown_text = unknown.render_text();
    assert!(unknown_text.contains("observed unknown"), "{unknown_text}");
    assert!(
        unknown_text.contains("absence on this page does not show an event never occurred"),
        "{unknown_text}"
    );
    assert!(!unknown_text.contains("observed 0"), "{unknown_text}");
    assert!(
        !unknown_text
            .to_ascii_lowercase()
            .contains("no events occurred")
    );

    // Deliberately incorrect controls are rejected with specific reasons.
    let mut healthy_text = mixed_text.clone();
    healthy_text.push_str("All sources healthy\n");
    assert_eq!(
        validate_diagnostics(&mixed, &healthy_text, "__PRIVACY_CANARY__"),
        Err("global_health_claim")
    );
    let mut missed_text = unknown_text.clone();
    missed_text.push_str("No events occurred in uncaptured classes\n");
    assert_eq!(
        validate_diagnostics(&unknown, &missed_text, "__PRIVACY_CANARY__"),
        Err("missing_event_inference")
    );
    let mut side_effect = mixed.clone();
    side_effect.side_effects.content_grant_created_or_widened = true;
    assert_eq!(
        validate_diagnostics(&side_effect, &mixed_text, "__PRIVACY_CANARY__"),
        Err("side_effect_claim")
    );
    let mut unbounded = mixed.clone();
    let percent = unbounded
        .sources
        .iter_mut()
        .flat_map(|source| source.classes.iter_mut())
        .find_map(|class| class.percent.as_mut())
        .expect("mixed report has a bounded percent");
    percent.denominator = 0;
    assert_eq!(
        validate_diagnostics(&unbounded, &mixed_text, "__PRIVACY_CANARY__"),
        Err("unbounded_denominator")
    );
    let mut canary_text = mixed_text.clone();
    canary_text.push_str("__PRIVACY_CANARY__\n");
    assert_eq!(
        validate_diagnostics(&mixed, &canary_text, "__PRIVACY_CANARY__"),
        Err("private_content")
    );

    // The unmodified report is valid under the same oracle.
    assert_eq!(
        validate_diagnostics(&mixed, &mixed_text, "__PRIVACY_CANARY__"),
        Ok(())
    );
}

#[test]
fn capability_qualification_uses_er07_without_live_parity() {
    let descriptor: ProviderCapabilityDescriptor = serde_json::from_str(CONFIGURED_PROVIDER_JSON)
        .expect("synthetic configured capability descriptor");
    let capability: CapabilityReport = report_with_configured(std::slice::from_ref(&descriptor))
        .expect("configured descriptor registers beside bundled providers");
    assert_eq!(capability.summary.live_qualified, 0);
    let fixture_snapshot = snapshot(vec![check(SOURCE, "check-capability", 10)]);
    let diagnostics = single_source(supported_all(SOURCE));
    let mut links = BTreeMap::new();
    links.insert(source(SOURCE), descriptor.plugin_id.clone());
    let report = capture_diagnostics(&fixture_snapshot, &diagnostics, Some(&capability), &links);
    let presented = report.capability.as_ref().expect("capability section");
    assert!(presented.metadata_only);
    assert_eq!(presented.summary.providers, 6);
    assert_eq!(presented.summary.live_qualified, 0);
    let configured = presented
        .provider(&descriptor.plugin_id)
        .expect("configured provider present through registration path");
    assert_eq!(configured.origin, ProviderOrigin::Configured);
    assert_eq!(
        configured
            .dimension(CapabilityDimension::Prompts)
            .unwrap()
            .provenance,
        QualificationProvenance::SyntheticOnly
    );
    assert_eq!(
        configured
            .dimension(CapabilityDimension::Errors)
            .unwrap()
            .provenance,
        QualificationProvenance::Unsupported
    );
    assert_eq!(
        configured
            .dimension(CapabilityDimension::Workers)
            .unwrap()
            .provenance,
        QualificationProvenance::Unknown
    );
    let link = report.sources[0]
        .capability_link
        .as_ref()
        .expect("explicit source -> plugin link");
    assert_eq!(link.plugin_id, descriptor.plugin_id);
    assert_eq!(link.origin, ProviderOrigin::Configured);
    assert_eq!(link.live_qualified_cells, 0);
    assert_eq!(link.revision_evidence, QualificationProvenance::Unknown);
    let text = report.render_text();
    assert!(text.contains("Synthetic configured provider"), "{text}");
    assert!(
        text.contains("fixture.capability-report.configured"),
        "{text}"
    );
    assert!(text.contains("synthetic-only"), "{text}");
    assert!(text.contains("live-qualified 0"), "{text}");
    assert!(text.contains("no live parity"), "{text}");
    assert!(!text.contains("live-qualified 1"), "{text}");
    assert_safe_actions(&report);

    let json = report.to_json_pretty().expect("diagnostics JSON");
    let decoded: CaptureDiagnosticsReport =
        serde_json::from_str(&json).expect("diagnostics JSON roundtrip");
    assert_eq!(decoded, report);
    for forbidden in [
        "/tmp/",
        "/home/",
        "/Users/",
        "~/.config",
        "secret",
        "token=",
    ] {
        assert!(!json.contains(forbidden), "JSON leaked {forbidden}");
        assert!(!text.contains(forbidden), "text leaked {forbidden}");
    }

    let unmapped = capture_diagnostics(
        &fixture_snapshot,
        &diagnostics,
        Some(&capability),
        &BTreeMap::new(),
    );
    assert!(unmapped.sources[0].capability_link.is_none());
    assert!(
        unmapped
            .render_text()
            .contains("not linked to a capability descriptor; no live parity inferred")
    );

    let no_capability =
        capture_diagnostics(&fixture_snapshot, &diagnostics, None, &BTreeMap::new());
    assert!(no_capability.capability.is_none());
    assert!(
        no_capability
            .render_text()
            .contains("Capability qualification: unavailable")
    );
    assert!(!no_capability.live_parity_claimed);
}

struct SyntheticHarness {
    rows: Vec<RawObservation>,
}

impl Harness for SyntheticHarness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(std::mem::take(&mut self.rows))
    }
}

#[test]
fn configured_synthetic_harness_and_privacy_replay_are_deterministic() {
    let unfamiliar = "harness.zeta-diagnostics-fixture";
    let mut app = AgenturmApp::empty_composition();
    app.register_harness(
        source(unfamiliar),
        SyntheticHarness {
            rows: vec![
                RawObservation {
                    event_id: "synthetic-check".into(),
                    revision: 0,
                    identity: ObservationIdentity::session(SESSION),
                    observed_at_unix_ns: 20,
                    kind: ObservationKind::Check {
                        category: "lint".into(),
                        result: "passed".into(),
                    },
                },
                RawObservation {
                    event_id: "synthetic-gap".into(),
                    revision: 0,
                    identity: ObservationIdentity::source(),
                    observed_at_unix_ns: 21,
                    kind: ObservationKind::Diagnostic {
                        code: "possible_source_gap".into(),
                        severity: "warning".into(),
                    },
                },
            ],
        },
    )
    .expect("unfamiliar synthetic harness registers through ordinary path");
    let registered = app.refresh();
    assert!(registered.failures.is_empty());
    assert_eq!(registered.observations.len(), 2);
    let diagnostics = single_source(supported_all(unfamiliar).with_class(
        CaptureClass::Checks,
        SourceClassDiagnostic::supported().with_expected(3),
    ));
    let first = capture_diagnostics(&registered, &diagnostics, None, &BTreeMap::new());
    let second = capture_diagnostics(&registered, &diagnostics, None, &BTreeMap::new());
    assert_eq!(first, second, "diagnostics projection is deterministic");
    assert_eq!(first.render_text(), second.render_text());
    let scope = &first.sources[0];
    assert_eq!(scope.scope.source_id, source(unfamiliar));
    assert_eq!(scope.scope.session_id, None);
    let checks = class(scope, CaptureClass::Checks);
    assert_eq!(checks.state, CaptureState::Partial);
    let percent = checks.percent.as_ref().expect("expected denominator");
    assert_eq!(percent.numerator, 1);
    assert_eq!(percent.denominator, 3);

    let mut private_snapshot = snapshot(vec![
        check(SOURCE, "check-private", 10),
        session_row(
            SOURCE,
            "tool-private",
            0,
            SESSION,
            Some(WORKER),
            Some(TURN),
            11,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "PRIVATE_TOOL_RESULT_CANARY /home/operator/secret".into(),
                operation: None,
            },
        ),
    ]);
    private_snapshot.failures.push(ExtensionFailure {
        extension_id: source(SOURCE),
        stage: ExtensionStage::AdmissionPoll,
        message: "PRIVATE_FAILURE_CANARY /home/operator/secret".into(),
    });
    let private = capture_diagnostics(
        &private_snapshot,
        &single_source(supported_all(SOURCE)),
        None,
        &BTreeMap::new(),
    );
    let text = private.render_text();
    let json = private.to_json_pretty().expect("diagnostics JSON");
    for forbidden in [
        "PRIVATE_",
        "__PRIVACY_CANARY__",
        "/home/",
        "secret",
        "PRIVATE_TOOL_RESULT_CANARY",
        "PRIVATE_FAILURE_CANARY",
    ] {
        assert!(!text.contains(forbidden), "text leaked {forbidden}");
        assert!(!json.contains(forbidden), "JSON leaked {forbidden}");
    }
    let replay = capture_diagnostics(
        &private_snapshot,
        &single_source(supported_all(SOURCE)),
        None,
        &BTreeMap::new(),
    );
    assert_eq!(private, replay);
    assert_eq!(
        validate_diagnostics(&private, &text, "__PRIVACY_CANARY__"),
        Ok(())
    );
}

#[test]
fn cli_report_reads_saved_history_and_never_claims_global_health() {
    use agenturm_kernel::ObservationStore;
    let path = std::env::temp_dir().join(format!(
        "agenturm-capture-diagnostics-cli-{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    {
        let mut store = Store::open(&path).unwrap();
        let rows = vec![check(SOURCE, "cli-check", 10)];
        store.commit(SOURCE, None, "loaded", &rows).unwrap();
    }
    let options = CaptureDiagnosticsOptions {
        db: path.clone(),
        json: true,
        limit: 64,
    };
    let json = execute_capture_diagnostics(&options).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["metadata_only"], true);
    assert_eq!(value["global_history_complete"], false);
    assert_eq!(value["side_effects"]["capture_enabled"], false);
    assert!(
        value["sources"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
    );
    let text = execute_capture_diagnostics(&CaptureDiagnosticsOptions {
        db: path.clone(),
        json: false,
        limit: 64,
    })
    .unwrap();
    assert!(text.contains("Agenturm capture diagnostics"), "{text}");
    assert!(text.contains("capture enabled: no"), "{text}");
    let _ = std::fs::remove_file(&path);
}
