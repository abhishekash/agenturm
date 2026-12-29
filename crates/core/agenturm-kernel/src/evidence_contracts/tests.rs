use super::*;
use crate::work_summary::{CoverageReason, CoverageState, EvidenceCoverage, SummaryValue};
use crate::{ExtensionId, ReadSnapshot};

fn source(value: &str) -> ExtensionId {
    ExtensionId::parse(value).expect("synthetic source id")
}

fn fact(
    source_id: &str,
    event_id: &str,
    session_id: Option<&str>,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
    observed_at_unix_ns: u64,
) -> FactRef {
    FactRef {
        source_id: source(source_id),
        session_id: session_id.map(str::to_owned),
        worker_id: worker_id.map(str::to_owned),
        turn_id: turn_id.map(str::to_owned),
        operation_id: None,
        event_id: event_id.into(),
        revision: 0,
        observed_at_unix_ns: (observed_at_unix_ns != 0).then_some(observed_at_unix_ns),
        snapshot_id: Some(ReadSnapshot::from(7)),
    }
}

fn token(value: &str) -> ArtifactRevisionToken {
    ArtifactRevisionToken::parse(value).expect("synthetic revision token")
}

fn artifact(revision: SummaryValue<ArtifactRevisionToken>) -> ArtifactRevision {
    ArtifactRevision {
        artifact_kind: ArtifactKind::parse("workspace").expect("synthetic artifact kind"),
        revision,
        origin: ArtifactRevisionOrigin::ProducerDeclared,
        fact: fact(
            "harness.fixture.alpha",
            "artifact-rev-a",
            Some("session-shared"),
            Some("worker-a"),
            Some("turn-shared"),
            100,
        ),
    }
}

fn context() -> ArtifactRevision {
    artifact(SummaryValue::Known(token(
        "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    )))
}

#[test]
fn fact_scope_preserves_exact_identity_and_cleans_empty_optional_parts() {
    let exact = fact(
        "harness.fixture.alpha",
        "event",
        Some("session-shared"),
        Some("worker-a"),
        Some("turn-shared"),
        100,
    );
    assert_eq!(
        fact_scope(&exact),
        Some(OutcomeScopeKey {
            source_id: source("harness.fixture.alpha"),
            session_id: "session-shared".into(),
            worker_id: Some("worker-a".into()),
            turn_id: Some("turn-shared".into()),
        })
    );

    let mut cleaned = exact;
    cleaned.worker_id = Some(String::new());
    cleaned.turn_id = None;
    let scope = fact_scope(&cleaned).expect("session scope remains exact");
    assert_eq!(scope.worker_id, None);
    assert_eq!(scope.turn_id, None);

    let source_scoped = fact(
        "harness.fixture.alpha",
        "event",
        None,
        Some("worker-a"),
        None,
        100,
    );
    assert_eq!(fact_scope(&source_scoped), None);
}

#[test]
fn only_recorded_links_with_known_revisions_are_exact() {
    let revision = context();

    let recorded = ArtifactLinkEvidence {
        basis: EvidenceBasis::Recorded,
        fact: revision.fact.clone(),
        artifact: SummaryValue::Known(revision.clone()),
    };
    let exact = recorded
        .exact_recorded_artifact()
        .expect("recorded link with a known revision is exact");
    assert_eq!(exact, &revision);
    assert_eq!(recorded.scope(), revision.scope());

    // Inferred-from-scope is never an exact revision link, even when the
    // scope and attached artifact happen to match.
    let inferred = ArtifactLinkEvidence {
        basis: EvidenceBasis::InferredFromScope,
        ..recorded.clone()
    };
    assert!(inferred.basis.is_inferred_from_scope());
    assert_eq!(inferred.exact_recorded_artifact(), None);

    for basis in [EvidenceBasis::Unknown, EvidenceBasis::Withheld] {
        let link = ArtifactLinkEvidence {
            basis,
            ..recorded.clone()
        };
        assert_eq!(link.exact_recorded_artifact(), None);
    }

    // Even a recorded link stays non-exact when the revision is missing or
    // only partial.
    for value in [
        SummaryValue::Unknown,
        SummaryValue::Withheld,
        SummaryValue::Absent,
        SummaryValue::NotApplicable,
        SummaryValue::Partial(token(
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        )),
    ] {
        let incomplete = artifact(value);
        let link = ArtifactLinkEvidence {
            basis: EvidenceBasis::Recorded,
            fact: incomplete.fact.clone(),
            artifact: SummaryValue::Known(incomplete),
        };
        assert_eq!(link.exact_recorded_artifact(), None);
    }

    let withheld = ArtifactLinkEvidence {
        basis: EvidenceBasis::Recorded,
        fact: revision.fact.clone(),
        artifact: SummaryValue::Withheld,
    };
    assert_eq!(withheld.exact_recorded_artifact(), None);
}

#[test]
fn artifact_revision_equality_requires_known_matching_tokens() {
    let left = context();
    let mut right = left.clone();
    assert!(left.same_revision(&right));

    right.revision = SummaryValue::Known(token(
        "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    ));
    assert!(!left.same_revision(&right));

    right.artifact_kind = ArtifactKind::parse("git_commit").expect("synthetic kind");
    right.revision = left.revision.clone();
    assert!(!left.same_revision(&right));

    let missing = artifact(SummaryValue::Unknown);
    assert!(!missing.same_revision(&missing));
    assert_eq!(missing.known_revision(), None);
    assert_eq!(missing.scope(), Some(fact_scope(&missing.fact).unwrap()));
}

#[test]
fn artifact_revision_origin_distinguishes_recorded_from_unknown_and_withheld() {
    assert!(ArtifactRevisionOrigin::ProducerDeclared.is_recorded());
    assert!(ArtifactRevisionOrigin::AuthorizedWorkspaceCapture.is_recorded());
    assert!(!ArtifactRevisionOrigin::Unknown.is_recorded());
    assert!(!ArtifactRevisionOrigin::Withheld.is_recorded());
    assert_eq!(
        ArtifactRevisionOrigin::default(),
        ArtifactRevisionOrigin::Unknown
    );
    assert_eq!(EvidenceBasis::default(), EvidenceBasis::Unknown);
    assert_eq!(
        EvidenceReferenceRole::default(),
        EvidenceReferenceRole::Primary
    );
    assert_ne!(EvidenceBasis::Recorded, EvidenceBasis::InferredFromScope);
    assert_ne!(EvidenceBasis::Unknown, EvidenceBasis::Withheld);
}

#[test]
fn bounded_tokens_reject_paths_controls_and_oversized_values() {
    assert_eq!(
        ArtifactKind::parse("workspace_tree").unwrap().as_str(),
        "workspace_tree"
    );
    assert_eq!(
        ArtifactRevisionToken::parse("sha256:abc123")
            .unwrap()
            .as_str(),
        "sha256:abc123"
    );
    for invalid in [
        "",
        "/tmp/private",
        "src/lib.rs",
        "../parent",
        "two..dots",
        "has space",
        "line\nbreak",
        "trailing-",
        "sha256:abc/def",
    ] {
        assert!(
            ArtifactKind::parse(invalid).is_err(),
            "artifact kind accepted {invalid:?}"
        );
        assert!(
            ArtifactRevisionToken::parse(invalid).is_err(),
            "revision token accepted {invalid:?}"
        );
    }
    assert!(ArtifactKind::parse("a".repeat(MAX_ARTIFACT_KIND_BYTES + 1)).is_err());
    assert!(ArtifactRevisionToken::parse("a".repeat(MAX_ARTIFACT_REVISION_BYTES + 1)).is_err());
    assert!(ArtifactKind::parse("a".repeat(MAX_ARTIFACT_KIND_BYTES)).is_ok());
    assert!(ArtifactRevisionToken::parse("a".repeat(MAX_ARTIFACT_REVISION_BYTES)).is_ok());
    assert_eq!(
        InvalidEvidenceToken.to_string(),
        "invalid bounded evidence token"
    );
}

fn capture_class(class: CaptureClass, state: CaptureState) -> CaptureClassCoverage {
    CaptureClassCoverage {
        class,
        state,
        observed: SummaryValue::Known(2),
        expected: SummaryValue::Known(3),
        reasons: vec![CaptureReason::CollectorDelayed],
    }
}

fn capture(state: CaptureState, classes: Vec<CaptureClassCoverage>) -> CaptureCoverage {
    CaptureCoverage {
        scope: CaptureScope {
            source_id: source("harness.fixture.alpha"),
            session_id: Some("session-shared".into()),
            worker_id: Some("worker-a".into()),
            turn_id: Some("turn-shared".into()),
            snapshot_id: Some(ReadSnapshot::from(7)),
        },
        state,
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
        classes,
        classes_truncated: false,
        reasons: vec![CaptureReason::MetadataOnly],
    }
}

#[test]
fn capture_coverage_keeps_unsupported_separate_from_zero_and_enforces_bounds() {
    let mut unsupported = capture_class(CaptureClass::Commands, CaptureState::Unsupported);
    unsupported.observed = SummaryValue::NotApplicable;
    unsupported.expected = SummaryValue::NotApplicable;
    assert!(unsupported.is_valid());
    assert!(unsupported.state.is_unsupported());

    // Unsupported is not a zero count.
    let mut zero = unsupported.clone();
    zero.observed = SummaryValue::Known(0);
    assert!(!zero.is_valid());

    let partial = capture(
        CaptureState::Partial,
        vec![
            capture_class(CaptureClass::Checks, CaptureState::Captured),
            capture_class(CaptureClass::Prompts, CaptureState::Partial),
            unsupported,
            capture_class(CaptureClass::ReportedEdits, CaptureState::MetadataOnly),
            capture_class(CaptureClass::RevisionLinks, CaptureState::Unavailable),
            capture_class(CaptureClass::DelegatedWorkerLinks, CaptureState::Unknown),
        ],
    );
    assert!(partial.is_valid());
    assert!(!partial.is_complete());
    assert_eq!(
        partial.class(CaptureClass::Commands).unwrap().state,
        CaptureState::Unsupported
    );
    assert_eq!(
        partial.class(CaptureClass::ReportedEdits).unwrap().state,
        CaptureState::MetadataOnly
    );
    assert!(partial.has_evidence_reason(CoverageReason::EarlierObservationsOmitted));
    assert_eq!(
        partial.scope.outcome_scope(),
        Some(OutcomeScopeKey {
            source_id: source("harness.fixture.alpha"),
            session_id: "session-shared".into(),
            worker_id: Some("worker-a".into()),
            turn_id: Some("turn-shared".into()),
        })
    );

    // Negative control: a complete bounded capture is not labeled partial.
    let complete = CaptureCoverage {
        state: CaptureState::Captured,
        evidence: EvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(3),
            receipt_sequence: Some(4),
            snapshot_id: Some(ReadSnapshot::from(7)),
            reasons: Vec::new(),
        },
        classes: vec![capture_class(CaptureClass::Checks, CaptureState::Captured)],
        classes_truncated: false,
        reasons: Vec::new(),
        ..partial.clone()
    };
    assert!(complete.is_valid());
    assert!(complete.is_complete());

    let mut truncated = partial.clone();
    truncated.classes = (0..=MAX_CAPTURE_CLASSES)
        .map(|_| capture_class(CaptureClass::Checks, CaptureState::Captured))
        .collect();
    assert!(!truncated.is_bounded());
    let mut too_many_reasons = partial;
    too_many_reasons.reasons = vec![CaptureReason::Unknown; MAX_CAPTURE_REASONS + 1];
    assert!(!too_many_reasons.is_bounded());
}

#[test]
fn capture_scope_validates_identity_parts_and_keeps_source_scope_unbound() {
    let scope = CaptureScope {
        source_id: source("harness.fixture.alpha"),
        session_id: None,
        worker_id: None,
        turn_id: None,
        snapshot_id: None,
    };
    assert!(scope.is_valid());
    assert_eq!(scope.outcome_scope(), None);

    let invalid = CaptureScope {
        session_id: Some("bad session".into()),
        ..scope
    };
    assert!(!invalid.is_valid());
}

#[test]
fn evidence_references_reuse_fact_scope_and_default_to_primary() {
    let fact = fact(
        "harness.fixture.alpha",
        "check-pass-a",
        Some("session-shared"),
        Some("worker-a"),
        Some("turn-shared"),
        200,
    );
    let reference: ReviewEvidenceRef = EvidenceReference {
        kind: EvidenceReferenceKind::Check,
        fact: fact.clone(),
        role: EvidenceReferenceRole::Primary,
    };
    let exception: ExceptionEvidenceRef = reference.clone();
    assert_eq!(exception, reference);
    assert_eq!(reference.scope(), fact_scope(&fact));
    assert_eq!(reference.role, EvidenceReferenceRole::Primary);
}
