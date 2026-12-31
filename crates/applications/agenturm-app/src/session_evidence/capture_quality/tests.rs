use super::*;
use crate::AgenturmApp;
use agenturm_kernel::{
    BackfillPhase, BackfillProgress, BackfillState, FileEdit, Harness, ObservationIdentity,
    RawObservation,
};

const SOURCE: &str = "harness.synthetic-capture";
const OTHER_SOURCE: &str = "harness.synthetic-capture-other";
const SESSION: &str = "session-synthetic";
const WORKER: &str = "worker-synthetic";
const TURN: &str = "turn-synthetic";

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
        history_snapshot_id: ReadSnapshot::from(9),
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

fn source_row(
    source_id: &str,
    event_id: &str,
    revision: u32,
    at: u64,
    kind: ObservationKind,
) -> Observation {
    Observation {
        harness_id: source(source_id),
        event_id: event_id.into(),
        revision,
        identity: ObservationIdentity::source(),
        observed_at_unix_ns: at,
        kind,
    }
}

fn check(source_id: &str, event_id: &str, revision: u32, at: u64) -> Observation {
    session_row(
        source_id,
        event_id,
        revision,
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

fn check_result(
    source_id: &str,
    event_id: &str,
    revision: u32,
    at: u64,
    result: &str,
) -> Observation {
    session_row(
        source_id,
        event_id,
        revision,
        SESSION,
        Some(WORKER),
        Some(TURN),
        at,
        ObservationKind::Check {
            category: "test".into(),
            result: result.into(),
        },
    )
}

fn diagnostic_row(
    source_id: &str,
    event_id: &str,
    revision: u32,
    at: u64,
    code: &str,
) -> Observation {
    session_row(
        source_id,
        event_id,
        revision,
        SESSION,
        Some(WORKER),
        Some(TURN),
        at,
        ObservationKind::Diagnostic {
            code: code.into(),
            severity: "warning".into(),
        },
    )
}

fn assert_metrics_carry_scope_and_coverage(report: &CaptureQualityReport) {
    let coverages: Vec<&CaptureCoverage> = report.sources.iter().chain(&report.runs).collect();
    assert_eq!(
        report.metrics.len(),
        coverages.len() * CAPTURE_CLASSES.len(),
        "every class in every scope has one metric"
    );
    for coverage in coverages {
        assert!(coverage.is_valid(), "invalid coverage: {coverage:?}");
        assert!(coverage.is_bounded(), "unbounded coverage: {coverage:?}");
        for class in CAPTURE_CLASSES {
            let metric = report
                .metric(&coverage.scope, class)
                .unwrap_or_else(|| panic!("missing metric for {class:?}"));
            assert_eq!(metric.scope, coverage.scope);
            assert_eq!(metric.coverage.scope_state, coverage.state);
            assert_eq!(metric.coverage.evidence_state, coverage.evidence.state);
            assert_eq!(
                metric.coverage.page_truncated,
                coverage.evidence.page_truncated
            );
            assert_eq!(
                metric.coverage.collection_truncated,
                coverage.evidence.collection_truncated
            );
            assert_eq!(metric.coverage.coverage_reasons, coverage.reasons);
        }
    }
}

#[test]
fn delayed_collector_is_partial_and_never_zero_fills_absent_classes() {
    let snapshot = snapshot(vec![check(SOURCE, "check-1", 0, 10)]);
    let report =
        project_capture_quality(&snapshot, &single_source(supported_all(SOURCE).delayed()));
    let coverage = report.source(&source(SOURCE)).expect("source coverage");
    assert_eq!(coverage.state, CaptureState::Partial);
    assert!(!coverage.evidence.page_truncated);
    assert!(coverage.evidence.collection_truncated);
    assert_eq!(coverage.evidence.state, CoverageState::Partial);
    assert!(
        coverage
            .evidence
            .has_reason(CoverageReason::CollectionLimitReached)
    );
    let checks = coverage.class(CaptureClass::Checks).unwrap();
    assert_eq!(checks.state, CaptureState::Partial);
    assert_eq!(checks.observed, SummaryValue::Partial(1));
    assert_eq!(checks.expected, SummaryValue::Unknown);
    assert!(checks.reasons.contains(&CaptureReason::CollectorDelayed));
    let commands = coverage.class(CaptureClass::Commands).unwrap();
    assert_eq!(commands.state, CaptureState::Unknown);
    assert_eq!(commands.observed, SummaryValue::Unknown);
    assert!(!matches!(commands.observed, SummaryValue::Known(0)));
    assert!(commands.reasons.contains(&CaptureReason::CollectorDelayed));
    assert!(coverage.reasons.contains(&CaptureReason::CollectorDelayed));
    assert!(!coverage.reasons.contains(&CaptureReason::SourceReadFailed));
    assert!(!coverage.is_complete());
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn source_read_failure_marks_unavailable_without_leaking_failure_message() {
    let mut snapshot = snapshot(vec![check(SOURCE, "check-1", 0, 10)]);
    snapshot.failures.push(ExtensionFailure {
        extension_id: source(SOURCE),
        stage: ExtensionStage::AdmissionPoll,
        message: "PRIVATE_SOURCE_FAILURE_SENTINEL".into(),
    });
    let report = project_capture_quality(&snapshot, &single_source(supported_all(SOURCE)));
    let coverage = report.source(&source(SOURCE)).expect("source coverage");
    assert_eq!(coverage.state, CaptureState::Unavailable);
    assert_eq!(coverage.evidence.state, CoverageState::Partial);
    assert!(coverage.evidence.collection_truncated);
    let checks = coverage.class(CaptureClass::Checks).unwrap();
    assert_eq!(checks.state, CaptureState::Unavailable);
    assert_eq!(checks.observed, SummaryValue::Unknown);
    assert_eq!(checks.expected, SummaryValue::Unknown);
    assert!(checks.reasons.contains(&CaptureReason::SourceReadFailed));
    assert!(!checks.reasons.contains(&CaptureReason::Unknown));
    assert!(!coverage.is_complete());
    assert!(!format!("{report:?}").contains("PRIVATE_SOURCE_FAILURE_SENTINEL"));
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn backfill_cutoff_and_discovery_scan_bounds_stay_explicit() {
    let mut snapshot = snapshot(vec![
        check(SOURCE, "check-1", 0, 10),
        check(SOURCE, "check-2", 0, 11),
    ]);
    snapshot.backfill.insert(
        source(SOURCE),
        BackfillProgress {
            state: BackfillState::Running,
            phase: Some(BackfillPhase::Messages),
            selected_sessions: 10,
        },
    );
    let discovery = DiscoveryCoverage {
        selected: 2,
        eligible: 5,
        open_selected: 0,
        open_found: 0,
        excluded_reviews: 0,
        outside_window: 3,
        outside_cap: 1,
        selected_reviews: 0,
        scan_partial: false,
        handles_partial: false,
    };
    let diagnostics = CaptureDiagnostics {
        sources: vec![supported_all(SOURCE).with_class(
            CaptureClass::Checks,
            SourceClassDiagnostic::supported().with_expected(4),
        )],
        discovery: Some(discovery),
        ..Default::default()
    };
    let report = project_capture_quality(&snapshot, &diagnostics);
    assert!(report.bounds.is_truncated());
    assert!(report.bounds.collection_truncated);
    assert_eq!(report.bounds.discovery, Some(discovery));
    assert_eq!(report.bounds.discovery.unwrap().outside_window, 3);
    let coverage = report.source(&source(SOURCE)).expect("source coverage");
    assert_eq!(coverage.state, CaptureState::Partial);
    assert!(coverage.evidence.collection_truncated);
    let checks = coverage.class(CaptureClass::Checks).unwrap();
    assert_eq!(checks.state, CaptureState::Partial);
    assert_eq!(checks.observed, SummaryValue::Partial(2));
    assert_eq!(checks.expected, SummaryValue::Known(4));
    assert!(checks.reasons.contains(&CaptureReason::BackfillLimited));
    let metric = report
        .metric(&coverage.scope, CaptureClass::Checks)
        .expect("checks metric");
    let percent = metric.percent.as_ref().expect("denominator known");
    assert_eq!(percent.numerator, 2);
    assert_eq!(percent.denominator, 4);
    assert_eq!(percent.value, 50);
    assert_eq!(percent.basis, CapturePercentBasis::LoadedPageBoundedScan);
    let label = percent.label();
    assert!(label.contains("loaded page"));
    assert!(label.contains("bounded scan"));
    assert!(!coverage.is_complete());
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn page_bounded_scan_exposes_counts_denominator_and_never_claims_complete_history() {
    let mut bounded_snapshot = snapshot(vec![
        check_result(SOURCE, "check-1", 0, 10, "failed"),
        check_result(SOURCE, "check-1", 1, 20, "passed"),
        check(SOURCE, "check-2", 0, 30),
    ]);
    bounded_snapshot.observations_truncated = true;
    let diagnostics = CaptureDiagnostics {
        sources: vec![supported_all(SOURCE).with_class(
            CaptureClass::Checks,
            SourceClassDiagnostic::supported().with_expected(5),
        )],
        retained_observations: Some(12),
        receipt_sequence: Some(4),
        ..Default::default()
    };
    let report = project_capture_quality(&bounded_snapshot, &diagnostics);
    assert_eq!(report.bounds.observations_loaded, 3);
    assert_eq!(report.bounds.observations_scanned, 2);
    assert_eq!(report.bounds.superseded_observations, 1);
    assert!(report.bounds.page_truncated);
    assert_eq!(report.bounds.retained_observations, Some(12));
    assert_eq!(report.bounds.receipt_sequence, Some(4));
    let coverage = report.source(&source(SOURCE)).expect("source coverage");
    assert_eq!(coverage.state, CaptureState::Partial);
    assert!(coverage.evidence.page_truncated);
    assert!(
        coverage
            .evidence
            .has_reason(CoverageReason::EarlierObservationsOmitted)
    );
    assert_eq!(coverage.evidence.retained_observations, Some(12));
    assert_eq!(coverage.evidence.receipt_sequence, Some(4));
    let checks = coverage.class(CaptureClass::Checks).unwrap();
    assert_eq!(checks.state, CaptureState::Partial);
    assert_eq!(checks.observed, SummaryValue::Partial(2));
    assert_eq!(checks.expected, SummaryValue::Known(5));
    assert!(checks.reasons.contains(&CaptureReason::PageLimited));
    let metric = report
        .metric(&coverage.scope, CaptureClass::Checks)
        .expect("checks metric");
    let percent = metric.percent.as_ref().expect("loaded page percent");
    assert_eq!(percent.value, 40);
    assert_eq!(percent.basis, CapturePercentBasis::LoadedPageBoundedScan);
    assert_eq!(percent.label(), "40% of loaded page (bounded scan)");
    assert!(!coverage.is_complete());
    assert_metrics_carry_scope_and_coverage(&report);

    let complete_snapshot = snapshot(vec![check(SOURCE, "check-1", 0, 10)]);
    let complete_report =
        project_capture_quality(&complete_snapshot, &single_source(supported_all(SOURCE)));
    let complete_coverage = complete_report.source(&source(SOURCE)).unwrap();
    let complete_metric = complete_report
        .metric(&complete_coverage.scope, CaptureClass::Checks)
        .unwrap();
    let complete_percent = complete_metric
        .percent
        .as_ref()
        .expect("complete scan percent");
    assert_eq!(complete_percent.value, 100);
    assert_eq!(
        complete_percent.basis,
        CapturePercentBasis::CompleteBoundedScan
    );
    assert!(complete_percent.label().contains("not global history"));
    assert_metrics_carry_scope_and_coverage(&complete_report);
}

#[test]
fn metadata_only_and_unsupported_states_stay_distinct_from_zero_and_missing() {
    let snapshot = snapshot(vec![
        session_row(
            SOURCE,
            "edit-1",
            0,
            SESSION,
            Some(WORKER),
            Some(TURN),
            10,
            ObservationKind::FileEdit(FileEdit {
                updated: 2,
                ..FileEdit::default()
            }),
        ),
        check(SOURCE, "check-1", 0, 11),
    ]);
    let diagnostics = single_source(
        supported_all(SOURCE)
            .with_class(
                CaptureClass::ReportedEdits,
                SourceClassDiagnostic::metadata_only(),
            )
            .with_class(CaptureClass::Commands, SourceClassDiagnostic::unsupported()),
    );
    let report = project_capture_quality(&snapshot, &diagnostics);
    let coverage = report.source(&source(SOURCE)).unwrap();
    let edits = coverage.class(CaptureClass::ReportedEdits).unwrap();
    assert_eq!(edits.state, CaptureState::MetadataOnly);
    assert_eq!(edits.observed, SummaryValue::Known(1));
    assert_eq!(edits.expected, SummaryValue::Unknown);
    assert_eq!(edits.reasons, vec![CaptureReason::MetadataOnly]);
    let commands = coverage.class(CaptureClass::Commands).unwrap();
    assert_eq!(commands.state, CaptureState::Unsupported);
    assert_eq!(commands.observed, SummaryValue::NotApplicable);
    assert_eq!(commands.expected, SummaryValue::NotApplicable);
    assert_eq!(commands.reasons, vec![CaptureReason::UnsupportedBySource]);
    assert!(!matches!(commands.observed, SummaryValue::Known(0)));
    assert!(!matches!(commands.observed, SummaryValue::Unknown));
    assert_eq!(coverage.state, CaptureState::Partial);
    assert!(!coverage.is_complete());
    assert!(coverage.is_valid());
    assert_metrics_carry_scope_and_coverage(&report);

    let all_metadata = project_capture_quality(
        &snapshot,
        &single_source(
            supported_all(SOURCE)
                .with_class(CaptureClass::Checks, SourceClassDiagnostic::metadata_only()),
        ),
    );
    // Only the checks class was changed to metadata-only, so the whole source
    // is not captured; metadata-only remains a distinct class state.
    let checks = all_metadata
        .source(&source(SOURCE))
        .unwrap()
        .class(CaptureClass::Checks)
        .unwrap();
    assert_eq!(checks.state, CaptureState::MetadataOnly);
    assert!(!checks.reasons.contains(&CaptureReason::UnsupportedBySource));
}

#[test]
fn corrected_source_revision_wins_without_double_count_or_stale_gap() {
    let snapshot = snapshot(vec![
        check_result(SOURCE, "check-1", 0, 10, "failed"),
        check_result(SOURCE, "check-1", 1, 20, "passed"),
        session_row(
            SOURCE,
            "prompt-1",
            0,
            SESSION,
            Some(WORKER),
            Some(TURN),
            11,
            ObservationKind::Message {
                role: "user".into(),
            },
        ),
        session_row(
            SOURCE,
            "prompt-1",
            1,
            SESSION,
            Some(WORKER),
            Some(TURN),
            21,
            ObservationKind::Message {
                role: "assistant".into(),
            },
        ),
        // Another source reusing event IDs must keep its own revision lineage.
        check_result(OTHER_SOURCE, "check-1", 0, 10, "passed"),
        // A source diagnostic correction replaces the older gap classification.
        source_row(
            OTHER_SOURCE,
            "gap-1",
            0,
            5,
            ObservationKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
        ),
        source_row(
            OTHER_SOURCE,
            "gap-1",
            1,
            6,
            ObservationKind::Diagnostic {
                code: "source_root_unavailable".into(),
                severity: "error".into(),
            },
        ),
    ]);
    let diagnostics = CaptureDiagnostics {
        sources: vec![supported_all(SOURCE), supported_all(OTHER_SOURCE)],
        ..Default::default()
    };
    let report = project_capture_quality(&snapshot, &diagnostics);
    let first = report.source(&source(SOURCE)).unwrap();
    assert_eq!(
        first.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Known(1),
        "corrected check counts once"
    );
    assert_eq!(
        first.class(CaptureClass::Prompts).unwrap().observed,
        SummaryValue::Known(0),
        "the latest prompt correction is not a user prompt"
    );
    assert_eq!(
        first.class(CaptureClass::Checks).unwrap().state,
        CaptureState::Captured
    );

    let second = report.source(&source(OTHER_SOURCE)).unwrap();
    assert_eq!(second.state, CaptureState::Unavailable);
    assert_eq!(
        second.class(CaptureClass::Checks).unwrap().state,
        CaptureState::Unavailable
    );
    assert!(second.reasons.contains(&CaptureReason::SourceUnavailable));
    assert!(
        !second.reasons.contains(&CaptureReason::CollectionLimited),
        "the superseded gap diagnostic must not survive"
    );
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn source_gap_stays_separate_from_agent_failure_completion_state() {
    let gap_snapshot = snapshot(vec![
        check(SOURCE, "check-1", 0, 10),
        diagnostic_row(SOURCE, "gap-1", 0, 9, "possible_source_gap"),
        session_row(
            SOURCE,
            "lifecycle-1",
            0,
            SESSION,
            Some(WORKER),
            Some(TURN),
            12,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: None,
            },
        ),
    ]);
    let gap_report = project_capture_quality(&gap_snapshot, &single_source(supported_all(SOURCE)));
    let gap_coverage = gap_report.source(&source(SOURCE)).unwrap();
    assert_eq!(gap_coverage.state, CaptureState::Partial);
    assert!(
        gap_coverage
            .reasons
            .contains(&CaptureReason::CollectionLimited)
    );
    assert!(
        !gap_coverage
            .reasons
            .contains(&CaptureReason::SourceReadFailed)
    );
    assert!(
        !gap_coverage
            .reasons
            .contains(&CaptureReason::SourceUnavailable)
    );
    let gap_checks = gap_coverage.class(CaptureClass::Checks).unwrap();
    assert_eq!(gap_checks.state, CaptureState::Partial);
    assert_eq!(gap_checks.observed, SummaryValue::Partial(1));
    assert!(
        gap_checks
            .reasons
            .contains(&CaptureReason::CollectionLimited)
    );

    // The same failed agent lifecycle without a source gap leaves capture
    // coverage complete: agent failures are not capture failures.
    let agent_failure_snapshot = snapshot(vec![
        check(SOURCE, "check-1", 0, 10),
        session_row(
            SOURCE,
            "lifecycle-1",
            0,
            SESSION,
            Some(WORKER),
            Some(TURN),
            12,
            ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: None,
            },
        ),
    ]);
    let agent_failure_report = project_capture_quality(
        &agent_failure_snapshot,
        &single_source(supported_all(SOURCE)),
    );
    let clean = agent_failure_report.source(&source(SOURCE)).unwrap();
    assert_eq!(clean.state, CaptureState::Captured);
    assert_eq!(clean.evidence.state, CoverageState::Complete);
    assert!(
        clean
            .class(CaptureClass::Checks)
            .unwrap()
            .reasons
            .is_empty()
    );
    assert_metrics_carry_scope_and_coverage(&agent_failure_report);
}

#[test]
fn per_source_and_run_scopes_isolate_same_session_turn_and_worker_ids() {
    let snapshot = snapshot(vec![
        session_row(
            SOURCE,
            "check-a1",
            0,
            "session-shared",
            Some("worker-a"),
            Some("turn-shared"),
            10,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        session_row(
            SOURCE,
            "check-a2",
            0,
            "session-shared",
            Some("worker-b"),
            Some("turn-shared"),
            11,
            ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        ),
        session_row(
            OTHER_SOURCE,
            "check-b1",
            0,
            "session-shared",
            Some("worker-a"),
            Some("turn-shared"),
            10,
            ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        ),
        // Gap scoped to worker-a's exact turn only: it must not taint worker-b
        // or the other source.
        session_row(
            SOURCE,
            "gap-a1",
            0,
            "session-shared",
            Some("worker-a"),
            Some("turn-shared"),
            9,
            ObservationKind::Diagnostic {
                code: "possible_source_gap".into(),
                severity: "warning".into(),
            },
        ),
    ]);
    let diagnostics = CaptureDiagnostics {
        sources: vec![supported_all(SOURCE), supported_all(OTHER_SOURCE)],
        ..Default::default()
    };
    let report = project_capture_quality(&snapshot, &diagnostics);
    let source_a = report.source(&source(SOURCE)).unwrap();
    assert_eq!(source_a.state, CaptureState::Partial);
    assert_eq!(
        source_a.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Partial(2)
    );
    let source_b = report.source(&source(OTHER_SOURCE)).unwrap();
    assert_eq!(source_b.state, CaptureState::Captured);
    assert_eq!(
        source_b.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Known(1)
    );
    assert_eq!(report.runs.len(), 3);

    let run_a1 = report
        .run(
            &source(SOURCE),
            "session-shared",
            Some("worker-a"),
            Some("turn-shared"),
        )
        .unwrap();
    assert_eq!(run_a1.state, CaptureState::Partial);
    assert_eq!(
        run_a1.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Partial(1)
    );
    assert!(
        run_a1
            .class(CaptureClass::Checks)
            .unwrap()
            .reasons
            .contains(&CaptureReason::CollectionLimited)
    );

    let run_a2 = report
        .run(
            &source(SOURCE),
            "session-shared",
            Some("worker-b"),
            Some("turn-shared"),
        )
        .unwrap();
    assert_eq!(run_a2.state, CaptureState::Captured);
    assert_eq!(
        run_a2.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Known(1)
    );

    let run_b1 = report
        .run(
            &source(OTHER_SOURCE),
            "session-shared",
            Some("worker-a"),
            Some("turn-shared"),
        )
        .unwrap();
    assert_eq!(run_b1.state, CaptureState::Captured);
    assert_eq!(
        run_b1.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Known(1)
    );
    assert!(
        report
            .run(
                &source(OTHER_SOURCE),
                "session-shared",
                Some("worker-b"),
                Some("turn-shared")
            )
            .is_none()
    );
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn permission_denied_and_revision_linkage_unavailable_are_explicit() {
    let snapshot = snapshot(vec![
        check(SOURCE, "check-1", 0, 10),
        check(OTHER_SOURCE, "check-2", 0, 11),
    ]);
    let diagnostics = CaptureDiagnostics {
        sources: vec![
            supported_all(SOURCE).permission_denied(),
            supported_all(OTHER_SOURCE).with_class(
                CaptureClass::RevisionLinks,
                SourceClassDiagnostic::unavailable(),
            ),
        ],
        ..Default::default()
    };
    let report = project_capture_quality(&snapshot, &diagnostics);
    let denied = report.source(&source(SOURCE)).unwrap();
    assert_eq!(denied.state, CaptureState::Unavailable);
    let denied_checks = denied.class(CaptureClass::Checks).unwrap();
    assert_eq!(denied_checks.state, CaptureState::Unavailable);
    assert_eq!(denied_checks.observed, SummaryValue::Unknown);
    assert!(
        denied_checks
            .reasons
            .contains(&CaptureReason::PermissionDenied)
    );

    let revision_missing = report.source(&source(OTHER_SOURCE)).unwrap();
    assert_eq!(revision_missing.state, CaptureState::Partial);
    let revision = revision_missing.class(CaptureClass::RevisionLinks).unwrap();
    assert_eq!(revision.state, CaptureState::Unavailable);
    assert_eq!(revision.observed, SummaryValue::Unknown);
    assert_eq!(revision.expected, SummaryValue::Unknown);
    assert!(
        revision
            .reasons
            .contains(&CaptureReason::RevisionLinkageUnavailable)
    );
    assert_metrics_carry_scope_and_coverage(&report);
}

#[test]
fn run_scope_projection_is_bounded_and_marks_scan_truncation() {
    let observations: Vec<Observation> = (0..MAX_CAPTURE_RUN_SCOPES + 6)
        .map(|index| {
            let session_id = format!("session-{index:03}");
            session_row(
                SOURCE,
                &format!("check-{index:03}"),
                0,
                &session_id,
                Some(WORKER),
                Some(TURN),
                10 + index as u64,
                ObservationKind::Check {
                    category: "test".into(),
                    result: "passed".into(),
                },
            )
        })
        .collect();
    let snapshot = snapshot(observations);
    let report = project_capture_quality(&snapshot, &single_source(supported_all(SOURCE)));
    assert_eq!(report.bounds.sources_seen, 1);
    assert_eq!(report.bounds.sources_scanned, 1);
    assert!(!report.bounds.sources_truncated);
    assert_eq!(report.bounds.run_scopes_seen, MAX_CAPTURE_RUN_SCOPES + 6);
    assert_eq!(report.bounds.run_scopes_scanned, MAX_CAPTURE_RUN_SCOPES);
    assert!(report.bounds.run_scopes_truncated);
    assert_eq!(report.bounds.max_run_scopes, MAX_CAPTURE_RUN_SCOPES);
    assert!(report.bounds.is_truncated());
    assert_eq!(report.runs.len(), MAX_CAPTURE_RUN_SCOPES);
    let source = report.source(&source(SOURCE)).unwrap();
    assert!(source.evidence.collection_truncated);
    assert!(source.reasons.contains(&CaptureReason::CollectionLimited));
    assert_eq!(source.state, CaptureState::Partial);
    assert_eq!(
        source.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Partial((MAX_CAPTURE_RUN_SCOPES + 6) as u64)
    );
    assert_metrics_carry_scope_and_coverage(&report);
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
fn registered_synthetic_harness_projects_through_normal_registration_path() {
    let unfamiliar = "harness.zeta-unfamiliar-capture-quality";
    let mut app = AgenturmApp::empty_composition();
    app.register_harness(
        source(unfamiliar),
        SyntheticHarness {
            rows: vec![
                RawObservation {
                    event_id: "synthetic-check".into(),
                    revision: 0,
                    identity: ObservationIdentity::session("session-synthetic"),
                    observed_at_unix_ns: 20,
                    kind: ObservationKind::Check {
                        category: "lint".into(),
                        result: "passed".into(),
                    },
                },
                RawObservation {
                    event_id: "synthetic-prompt".into(),
                    revision: 0,
                    identity: ObservationIdentity {
                        scope: ObservationScope::Session,
                        session_id: Some("session-synthetic".into()),
                        worker_id: Some("worker-synthetic".into()),
                        turn_id: Some("turn-synthetic".into()),
                        operation_id: None,
                    },
                    observed_at_unix_ns: 21,
                    kind: ObservationKind::Message {
                        role: "user".into(),
                    },
                },
            ],
        },
    )
    .expect("unfamiliar synthetic harness registers through ordinary path");
    let snapshot = app.refresh();
    assert!(snapshot.failures.is_empty());
    assert_eq!(snapshot.observations.len(), 2);
    let report = project_capture_quality(&snapshot, &single_source(supported_all(unfamiliar)));
    let coverage = report.source(&source(unfamiliar)).expect("source coverage");
    assert_eq!(coverage.state, CaptureState::Captured);
    assert_eq!(
        coverage.class(CaptureClass::Checks).unwrap().observed,
        SummaryValue::Known(1)
    );
    assert_eq!(
        coverage.class(CaptureClass::Prompts).unwrap().observed,
        SummaryValue::Known(1)
    );
    assert_metrics_carry_scope_and_coverage(&report);
}
