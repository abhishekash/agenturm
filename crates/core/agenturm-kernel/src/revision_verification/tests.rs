use crate::artifact_revision::{
    ArtifactRevisionCapability, ArtifactRevisionLink, ArtifactRevisionObservation,
    ArtifactRevisionValue, ObservationArtifactRevisionOrigin, project_artifact_revisions,
};
use crate::evidence_contracts::{
    ArtifactRevisionOrigin, ArtifactRevisionToken, EvidenceReferenceKind,
};
use crate::revision_verification::{
    AcknowledgementState, CheckRevisionVerdict, CompletionContradictionKind,
    MAX_REVISION_ARTIFACTS_PER_SCOPE, MAX_REVISION_CONTRADICTIONS, MAX_REVISION_EVIDENCE_REFS,
    MAX_REVISION_LINKS_PER_SCOPE, ReviewerAcknowledgement, RevisionEvidenceGap, RevisionLinkState,
    RevisionVerdict, apply_reviewer_acknowledgement, reduce_revision_verification,
    reduce_revision_verification_from_projection,
};
use crate::verification_outcome::reduce_verification_outcomes;
use crate::work_summary::{
    CheckResult, CoverageState, OutcomeState, SummaryValue, VerificationStatus,
};
use crate::{
    ExtensionId, ExtensionPlugin, FileEdit, Harness, Kernel, Observation, ObservationIdentity,
    ObservationKind, RawObservation, ReadSnapshot, RelationshipKind, WorkerSpawn,
};

const SOURCE: &str = "harness.synthetic-er08";
const OTHER_SOURCE: &str = "harness.synthetic-er08-other";
const SESSION: &str = "er08-session";
const OTHER_SESSION: &str = "er08-other-session";
const TURN: &str = "er08-turn";
const OTHER_TURN: &str = "er08-other-turn";
const WORKER: &str = "er08-worker";
const OTHER_WORKER: &str = "er08-other-worker";
const SNAPSHOT: u64 = 7;

fn known(index: usize) -> String {
    format!("sha256:{:064x}", index)
}

fn token(index: usize) -> ArtifactRevisionToken {
    ArtifactRevisionToken::parse(known(index)).expect("synthetic revision token")
}

fn op_for(event_id: &str) -> String {
    format!("op-{event_id}")
}

fn base(event_id: &str, revision: u32, at: u64, kind: ObservationKind) -> Observation {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = Some(TURN.into());
    Observation {
        harness_id: ExtensionId::parse(SOURCE).unwrap(),
        event_id: event_id.into(),
        revision,
        identity,
        observed_at_unix_ns: at,
        kind,
    }
}

fn with_source(mut row: Observation, source: &str) -> Observation {
    row.harness_id = ExtensionId::parse(source).unwrap();
    row
}

fn with_session(mut row: Observation, session: &str) -> Observation {
    row.identity.session_id = Some(session.into());
    row
}

fn with_worker(mut row: Observation, worker: Option<&str>) -> Observation {
    row.identity.worker_id = worker.map(str::to_owned);
    row
}

fn with_turn(mut row: Observation, turn: Option<&str>) -> Observation {
    row.identity.turn_id = turn.map(str::to_owned);
    row
}

fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
    let mut row = base(
        event_id,
        0,
        at,
        ObservationKind::Check {
            category: category.into(),
            result: result.into(),
        },
    );
    row.identity.operation_id = Some(op_for(event_id));
    row
}

fn edit(event_id: &str, at: u64) -> Observation {
    let mut row = base(
        event_id,
        0,
        at,
        ObservationKind::FileEdit(FileEdit {
            added: 1,
            ..FileEdit::default()
        }),
    );
    row.identity.operation_id = Some(op_for(event_id));
    row
}

fn lifecycle(event_id: &str, at: u64, state: &str) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    )
}

fn lifecycle_with_reason(event_id: &str, at: u64, state: &str, reason: &str) -> Observation {
    base(
        event_id,
        0,
        at,
        ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: Some(reason.into()),
        },
    )
}

fn artifact_obs(
    event_id: &str,
    at: u64,
    revision_index: Option<usize>,
    origin: ObservationArtifactRevisionOrigin,
    linked_event: Option<&str>,
) -> Observation {
    artifact_obs_kind(
        event_id,
        at,
        "workspace",
        revision_index,
        origin,
        linked_event,
    )
}

fn artifact_obs_kind(
    event_id: &str,
    at: u64,
    kind: &str,
    revision_index: Option<usize>,
    origin: ObservationArtifactRevisionOrigin,
    linked_event: Option<&str>,
) -> Observation {
    let revision = match revision_index {
        Some(index) => ArtifactRevisionValue::Known(known(index)),
        None => ArtifactRevisionValue::Unknown,
    };
    let linked_fact = linked_event.map(|target| ArtifactRevisionLink {
        event_id: target.into(),
        revision: 0,
        operation_id: Some(op_for(target)),
    });
    base(
        event_id,
        0,
        at,
        ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
            artifact_kind: kind.into(),
            revision,
            origin,
            linked_fact,
        }),
    )
}

fn scope(
    source: &str,
    session: &str,
    worker: Option<&str>,
    turn: Option<&str>,
) -> crate::verification_outcome::OutcomeScopeKey {
    crate::verification_outcome::OutcomeScopeKey {
        source_id: ExtensionId::parse(source).unwrap(),
        session_id: session.into(),
        worker_id: worker.map(str::to_owned),
        turn_id: turn.map(str::to_owned),
    }
}

fn default_scope() -> crate::verification_outcome::OutcomeScopeKey {
    scope(SOURCE, SESSION, Some(WORKER), Some(TURN))
}

fn reduce(rows: &[Observation]) -> crate::revision_verification::RevisionVerificationReduction {
    reduce_revision_verification(rows, Some(ReadSnapshot::from(SNAPSHOT)), false)
}

fn reduce_truncated(
    rows: &[Observation],
    page_truncated: bool,
) -> crate::revision_verification::RevisionVerificationReduction {
    reduce_revision_verification(rows, Some(ReadSnapshot::from(SNAPSHOT)), page_truncated)
}

fn artifact_token(artifact: &crate::evidence_contracts::ArtifactRevision) -> Option<&str> {
    artifact.known_revision().map(ArtifactRevisionToken::as_str)
}

#[test]
fn exact_recorded_revision_pass_and_fail_stay_distinct() {
    let rows = vec![
        artifact_obs(
            "artifact-pass",
            100,
            Some(1),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction.scope(&default_scope()).expect("scope present");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.verdict, RevisionVerdict::PassedForRecordedRevision);
    assert_eq!(scoped.verdict.as_str(), "passed_for_recorded_revision");
    assert!(scoped.verdict.is_exact_recorded_revision());
    assert_eq!(scoped.checks.len(), 1);
    let assessment = &scoped.checks[0];
    assert_eq!(assessment.result, CheckResult::Passed);
    assert_eq!(assessment.link_state, RevisionLinkState::Exact);
    assert_eq!(
        assessment.verdict,
        CheckRevisionVerdict::PassedForRecordedRevision
    );
    assert!(assessment.matches_selected_artifact);
    assert_eq!(
        assessment.linked_artifact.as_ref().and_then(artifact_token),
        Some(known(1).as_str())
    );
    assert_eq!(
        scoped
            .exact_selected_artifact
            .as_ref()
            .and_then(artifact_token),
        Some(known(1).as_str())
    );
    assert_eq!(
        scoped
            .selected_artifact
            .as_ref()
            .map(|artifact| &artifact.origin),
        Some(&ArtifactRevisionOrigin::ProducerDeclared)
    );
    assert!(scoped.contradictions.is_empty());
    assert_eq!(scoped.coverage.outcome_coverage, CoverageState::Complete);
    assert!(scoped.coverage.is_complete());
    assert!(scoped.evidence_refs.iter().any(|reference| {
        reference.kind == EvidenceReferenceKind::ArtifactRevision
            && reference.fact.event_id == "artifact-pass"
    }));
    assert!(scoped.evidence_refs.iter().all(|reference| {
        reference.fact.source_id.as_str() == SOURCE
            && reference.fact.session_id.as_deref() == Some(SESSION)
            && reference.fact.worker_id.as_deref() == Some(WORKER)
            && reference.fact.turn_id.as_deref() == Some(TURN)
    }));

    let failed_rows = vec![
        artifact_obs(
            "artifact-fail",
            100,
            Some(2),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-fail"),
        ),
        check("check-fail", 200, "test", "failed"),
        lifecycle("complete-fail", 250, "completed"),
    ];
    let reduction = reduce(&failed_rows);
    let scoped = reduction.scope(&default_scope()).expect("failed scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.verdict, RevisionVerdict::FailedForRecordedRevision);
    assert_eq!(scoped.verdict.as_str(), "failed_for_recorded_revision");
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::FailedForRecordedRevision
    );
    assert!(scoped.checks[0].matches_selected_artifact);
    assert!(scoped.contradictions.iter().any(|entry| {
        entry.kind == CompletionContradictionKind::FailedCheck
            && entry.facts.iter().any(|fact| fact.event_id == "check-fail")
    }));
}

#[test]
fn no_op_or_unlinked_check_never_becomes_recorded_revision_proof() {
    // Passing result without any source revision evidence.
    let unlinked = vec![
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&unlinked);
    let scoped = reduction.scope(&default_scope()).expect("unlinked scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.verdict.as_str(), "revision_or_coverage_unknown");
    assert!(!scoped.verdict.is_exact_recorded_revision());
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::Missing);
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::RevisionUnknown
    );
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::NoRecordedArtifactRevision)
    );
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::MissingExactLink)
    );

    // A standalone artifact revision cannot link itself to a passing check.
    let standalone = vec![
        artifact_obs(
            "artifact-standalone",
            100,
            Some(3),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            None,
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&standalone);
    let scoped = reduction.scope(&default_scope()).expect("standalone scope");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::Missing);
    assert!(scoped.exact_selected_artifact.is_some());
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::MissingExactLink)
    );

    // Unknown or withheld origin linkage is never exact.
    for origin in [
        ObservationArtifactRevisionOrigin::Unknown,
        ObservationArtifactRevisionOrigin::Withheld,
    ] {
        let rows = vec![
            artifact_obs("artifact-link", 100, Some(4), origin, Some("check-pass")),
            check("check-pass", 200, "test", "passed"),
        ];
        let reduction = reduce(&rows);
        let scoped = reduction.scope(&default_scope()).expect("origin scope");
        assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
        assert_eq!(scoped.checks[0].link_state, RevisionLinkState::NonExact);
        assert_eq!(
            scoped.checks[0].verdict,
            CheckRevisionVerdict::RevisionUnknown
        );
        assert!(scoped.coverage.has_gap(RevisionEvidenceGap::NonExactLink));
    }

    // A recorded link with an unknown revision token is not exact.
    let unknown_revision = vec![
        artifact_obs(
            "artifact-unknown-rev",
            100,
            None,
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
    ];
    let reduction = reduce(&unknown_revision);
    let scoped = reduction
        .scope(&default_scope())
        .expect("unknown revision scope");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::NonExact);
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::SelectedArtifactRevisionNotExact)
    );

    // A link for another operation identity does not attach to this check.
    let mut wrong_operation = artifact_obs(
        "artifact-wrong-op",
        100,
        Some(5),
        ObservationArtifactRevisionOrigin::ProducerDeclared,
        Some("check-pass"),
    );
    if let ObservationKind::ArtifactRevision(payload) = &mut wrong_operation.kind {
        payload.linked_fact = Some(ArtifactRevisionLink {
            event_id: "check-pass".into(),
            revision: 0,
            operation_id: Some("op-sibling".into()),
        });
    }
    let rows = vec![wrong_operation, check("check-pass", 200, "test", "passed")];
    let reduction = reduce(&rows);
    assert_eq!(reduction.unresolved_links, 1);
    let scoped = reduction.scope(&default_scope()).expect("wrong op scope");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::Missing);

    // Conflicting exact links to two different revisions never pick one.
    let conflicting = vec![
        artifact_obs(
            "artifact-a",
            100,
            Some(6),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        artifact_obs(
            "artifact-b",
            110,
            Some(7),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
    ];
    let reduction = reduce(&conflicting);
    let scoped = reduction
        .scope(&default_scope())
        .expect("conflicting scope");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::Conflicting);
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::RevisionUnknown
    );
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::ConflictingExactLinks)
    );
}

#[test]
fn old_or_other_revision_never_validates_selected_artifact() {
    // Check passed for revision 8, but the latest recorded artifact is 9.
    let rows = vec![
        artifact_obs(
            "artifact-old",
            100,
            Some(8),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 150, "test", "passed"),
        artifact_obs(
            "artifact-new",
            300,
            Some(9),
            ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
            None,
        ),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction.scope(&default_scope()).expect("old scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(
        scoped.checks[0].link_state,
        RevisionLinkState::Exact,
        "the link itself is exact for the old revision"
    );
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::OtherRevision
    );
    assert!(!scoped.checks[0].matches_selected_artifact);
    assert_eq!(
        scoped.checks[0]
            .linked_artifact
            .as_ref()
            .and_then(artifact_token),
        Some(known(8).as_str())
    );
    assert_eq!(
        scoped
            .exact_selected_artifact
            .as_ref()
            .and_then(artifact_token),
        Some(known(9).as_str())
    );
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::LinkedDifferentRevision)
    );

    // Same token but a different artifact kind is still another revision.
    let kind_mismatch = vec![
        artifact_obs_kind(
            "artifact-old-kind",
            100,
            "workspace",
            Some(10),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 150, "test", "passed"),
        artifact_obs_kind(
            "artifact-new-kind",
            300,
            "git_commit",
            Some(10),
            ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
            None,
        ),
    ];
    let reduction = reduce(&kind_mismatch);
    let scoped = reduction.scope(&default_scope()).expect("kind scope");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert!(!scoped.checks[0].matches_selected_artifact);
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::OtherRevision
    );
}

#[test]
fn existing_chronology_remains_compatible_and_stale_pass_is_marked_chronological() {
    // fail -> pass -> later edit: existing chronology stays Stale and the
    // revision verdict is explicitly chronological, never exact proof.
    let rows = vec![
        check("check-fail", 100, "test", "failed"),
        artifact_obs(
            "artifact-pass",
            110,
            Some(12),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        artifact_obs(
            "artifact-edit",
            300,
            Some(13),
            ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
            Some("edit-after"),
        ),
        edit("edit-after", 300),
        lifecycle("complete", 400, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction.scope(&default_scope()).expect("stale scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Stale);
    assert_eq!(scoped.verdict, RevisionVerdict::PassedBeforeLaterChange);
    assert_eq!(scoped.verdict.as_str(), "passed_before_later_change");
    assert!(!scoped.verdict.is_exact_recorded_revision());
    assert_eq!(scoped.checks.len(), 1);
    assert_eq!(scoped.checks[0].result, CheckResult::Passed);
    assert!(scoped.checks[0].stale);
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::PassedBeforeLaterChange
    );
    assert_eq!(scoped.checks[0].changes_after.len(), 1);
    assert_eq!(scoped.checks[0].changes_after[0].event_id, "edit-after");
    assert!(scoped.contradictions.iter().any(|entry| {
        entry.kind == CompletionContradictionKind::StaleCheck
            && entry.facts.iter().any(|fact| fact.event_id == "edit-after")
    }));
    assert!(scoped.contradictions.iter().any(|entry| {
        entry.kind == CompletionContradictionKind::IntermittentAttempts
            && entry.check.as_ref().is_some_and(|key| key.check == "test")
    }));

    // A stale chronological pass without any artifact revision still reports
    // passed_before_later_change rather than exact revision proof.
    let no_artifact = vec![
        check("check-pass", 100, "test", "passed"),
        edit("edit-after", 300),
    ];
    let reduction = reduce(&no_artifact);
    let scoped = reduction.scope(&default_scope()).expect("no artifact");
    assert_eq!(scoped.verdict, RevisionVerdict::PassedBeforeLaterChange);
    assert_eq!(scoped.checks[0].link_state, RevisionLinkState::Missing);
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::NoRecordedArtifactRevision)
    );

    // A recorded failure is never converted into stale or pass.
    let failed_then_edit = vec![
        artifact_obs(
            "artifact-fail",
            100,
            Some(14),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-fail"),
        ),
        check("check-fail", 110, "test", "failed"),
        edit("edit-after", 200),
        lifecycle("complete", 300, "completed"),
    ];
    let reduction = reduce(&failed_then_edit);
    let scoped = reduction
        .scope(&default_scope())
        .expect("failed edit scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Failed);
    assert_eq!(scoped.verdict, RevisionVerdict::FailedForRecordedRevision);
    assert!(!scoped.checks[0].stale);
    assert!(!scoped.checks[0].ordering_unknown);
}

#[test]
fn sibling_source_and_worker_checks_stay_isolated() {
    let other_source_pass = with_source(
        check("other-source-pass", 100, "test", "passed"),
        OTHER_SOURCE,
    );
    let mut other_source_artifact = with_source(
        artifact_obs(
            "other-source-artifact",
            90,
            Some(20),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("other-source-pass"),
        ),
        OTHER_SOURCE,
    );
    let other_worker_pass = with_worker(
        with_turn(
            check("other-worker-pass", 100, "test", "passed"),
            Some(OTHER_TURN),
        ),
        Some(OTHER_WORKER),
    );
    let mut other_worker_artifact = with_worker(
        with_turn(
            artifact_obs(
                "other-worker-artifact",
                90,
                Some(21),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("other-worker-pass"),
            ),
            Some(OTHER_TURN),
        ),
        Some(OTHER_WORKER),
    );
    other_source_artifact.identity.operation_id = None;
    other_worker_artifact.identity.operation_id = None;
    let rows = vec![
        artifact_obs(
            "artifact-failed",
            90,
            Some(22),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-failed"),
        ),
        check("check-failed", 100, "test", "failed"),
        other_source_pass,
        other_source_artifact,
        other_worker_pass,
        other_worker_artifact,
    ];
    let reduction = reduce(&rows);
    let failed = reduction.scope(&default_scope()).expect("failed worker");
    assert_eq!(failed.verdict, RevisionVerdict::FailedForRecordedRevision);
    let source_scope = scope(OTHER_SOURCE, SESSION, Some(WORKER), Some(TURN));
    let source = reduction.scope(&source_scope).expect("other source");
    assert_eq!(source.verdict, RevisionVerdict::PassedForRecordedRevision);
    let worker_scope = scope(SOURCE, SESSION, Some(OTHER_WORKER), Some(OTHER_TURN));
    let worker = reduction.scope(&worker_scope).expect("other worker");
    assert_eq!(worker.verdict, RevisionVerdict::PassedForRecordedRevision);
    assert!(failed.contradictions.iter().all(|entry| {
        entry.facts.iter().all(|fact| {
            fact.source_id.as_str() == SOURCE
                && fact.worker_id.as_deref() == Some(WORKER)
                && fact.turn_id.as_deref() == Some(TURN)
        })
    }));
}

#[test]
fn completed_with_failed_or_stale_check_reports_contradiction() {
    // Exact failed check for the selected revision.
    let exact_fail = vec![
        artifact_obs(
            "artifact-fail",
            100,
            Some(30),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-fail"),
        ),
        check("check-fail", 200, "test", "failed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&exact_fail);
    let scoped = reduction.scope(&default_scope()).expect("exact fail");
    assert_eq!(scoped.verdict, RevisionVerdict::FailedForRecordedRevision);
    assert_eq!(scoped.contradictions.len(), 1);
    assert_eq!(
        scoped.contradictions[0].kind,
        CompletionContradictionKind::FailedCheck
    );
    assert_eq!(
        scoped.contradictions[0]
            .check
            .as_ref()
            .map(|key| key.check.as_str()),
        Some("test")
    );

    // Unlinked failed check still contradicts completion but is not exact
    // revision evidence.
    let unlinked_fail = vec![
        check("check-fail", 200, "test", "failed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&unlinked_fail);
    let scoped = reduction.scope(&default_scope()).expect("unlinked fail");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(scoped.contradictions.len(), 1);
    assert_eq!(
        scoped.contradictions[0].kind,
        CompletionContradictionKind::FailedCheck
    );

    // Stale pass contradicts completion and keeps only chronological wording.
    let stale = vec![
        check("check-pass", 100, "test", "passed"),
        edit("edit-after", 200),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&stale);
    let scoped = reduction
        .scope(&default_scope())
        .expect("stale contradiction");
    assert_eq!(scoped.verdict, RevisionVerdict::PassedBeforeLaterChange);
    assert!(scoped.contradictions.iter().any(|entry| {
        entry.kind == CompletionContradictionKind::StaleCheck
            && entry.check.as_ref().is_some_and(|key| key.check == "test")
    }));
}

#[test]
fn completed_without_applicable_check_is_explicit_and_bounded_by_coverage() {
    let completed = vec![lifecycle("complete", 250, "completed")];
    let reduction = reduce(&completed);
    let scoped = reduction.scope(&default_scope()).expect("no check scope");
    assert_eq!(
        scoped.verification_status,
        VerificationStatus::Unknown,
        "existing chronology remains unknown without checks"
    );
    assert_eq!(scoped.verdict, RevisionVerdict::NoApplicableCheckRecorded);
    assert_eq!(scoped.verdict.as_str(), "no_applicable_check_recorded");
    assert!(scoped.checks.is_empty());
    assert!(scoped.coverage.is_complete());
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::NoRecordedCheck)
    );
    assert_eq!(scoped.contradictions.len(), 1);
    assert_eq!(
        scoped.contradictions[0].kind,
        CompletionContradictionKind::NoApplicableCheck
    );
    assert_eq!(scoped.contradictions[0].facts[0].event_id, "complete");

    // On a truncated page absence of a visible check is not proof of absence.
    let truncated = reduce_truncated(&completed, true);
    let scoped = truncated
        .scope(&default_scope())
        .expect("truncated no check");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert!(scoped.coverage.is_partial());
    assert!(scoped.coverage.page_truncated);
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::PartialOutcomeCoverage)
    );
    assert!(
        !scoped
            .coverage
            .has_gap(RevisionEvidenceGap::NoRecordedCheck)
    );
    assert!(scoped.contradictions.is_empty());

    // A check in a sibling worker scope never becomes a check for the parent.
    let sibling_check = vec![
        with_worker(lifecycle("parent-complete", 300, "completed"), None),
        with_worker(
            with_turn(
                check("worker-pass", 100, "test", "passed"),
                Some(OTHER_TURN),
            ),
            Some(OTHER_WORKER),
        ),
    ];
    let reduction = reduce(&sibling_check);
    let parent = reduction
        .scope(&scope(SOURCE, SESSION, None, Some(TURN)))
        .expect("parent scope");
    assert_eq!(parent.verdict, RevisionVerdict::NoApplicableCheckRecorded);
    assert!(parent.checks.is_empty());
    assert!(
        parent
            .contradictions
            .iter()
            .any(|entry| { entry.kind == CompletionContradictionKind::NoApplicableCheck })
    );
    let worker = reduction
        .scope(&scope(
            SOURCE,
            SESSION,
            Some(OTHER_WORKER),
            Some(OTHER_TURN),
        ))
        .expect("worker scope");
    assert_eq!(worker.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert!(worker.contradictions.is_empty());
}

#[test]
fn completed_parent_with_failed_delegated_worker_detects_contradiction() {
    let parent_completed = with_worker(
        with_turn(
            lifecycle("parent-complete", 400, "completed"),
            Some("turn-parent"),
        ),
        None,
    );
    let worker_failed = with_worker(
        with_turn(
            lifecycle_with_reason("worker-failed", 300, "failed", "synthetic_failure"),
            Some("turn-worker"),
        ),
        Some("worker-amber"),
    );
    let mut spawn = with_worker(
        with_turn(
            base(
                "worker-spawn",
                0,
                250,
                ObservationKind::WorkerSpawn(WorkerSpawn {
                    child_worker_id: "worker-amber".into(),
                }),
            ),
            Some("turn-parent"),
        ),
        None,
    );
    spawn.identity.operation_id = Some("op-spawn".into());
    let rows = vec![parent_completed.clone(), worker_failed.clone(), spawn];
    let reduction = reduce(&rows);
    let parent_scope = scope(SOURCE, SESSION, None, Some("turn-parent"));
    let parent = reduction.scope(&parent_scope).expect("parent scope");
    assert_eq!(parent.verdict, RevisionVerdict::NoApplicableCheckRecorded);
    let delegated = parent
        .contradictions
        .iter()
        .find(|entry| entry.kind == CompletionContradictionKind::FailedDelegatedWorker)
        .expect("failed delegated worker contradiction");
    assert_eq!(
        delegated.worker_scope,
        Some(scope(
            SOURCE,
            SESSION,
            Some("worker-amber"),
            Some("turn-worker")
        ))
    );
    assert!(
        delegated
            .facts
            .iter()
            .any(|fact| fact.event_id == "worker-failed")
    );
    assert!(
        delegated
            .facts
            .iter()
            .any(|fact| fact.event_id == "worker-spawn")
    );
    let child = reduction
        .scope(&scope(
            SOURCE,
            SESSION,
            Some("worker-amber"),
            Some("turn-worker"),
        ))
        .expect("child scope");
    assert_eq!(
        child.outcome.as_ref().map(|outcome| outcome.state),
        Some(OutcomeState::Failed)
    );

    // Implicit same-session child worker without a spawn fact still counts,
    // while a failed worker in another session never attaches to the parent.
    let mut other_session_failed = with_worker(
        with_turn(
            lifecycle("other-session-failed", 300, "failed"),
            Some("turn-other"),
        ),
        Some(OTHER_WORKER),
    );
    other_session_failed = with_session(other_session_failed, OTHER_SESSION);
    let implicit = vec![
        parent_completed.clone(),
        worker_failed.clone(),
        other_session_failed,
    ];
    let reduction = reduce(&implicit);
    let parent = reduction.scope(&parent_scope).expect("implicit parent");
    let delegated: Vec<_> = parent
        .contradictions
        .iter()
        .filter(|entry| entry.kind == CompletionContradictionKind::FailedDelegatedWorker)
        .collect();
    assert_eq!(delegated.len(), 1);
    assert_eq!(
        delegated[0].worker_scope,
        Some(scope(
            SOURCE,
            SESSION,
            Some("worker-amber"),
            Some("turn-worker")
        ))
    );

    // A completed worker is not contradicted by a failed sibling worker.
    let completed_worker = with_worker(
        with_turn(
            lifecycle("worker-done", 400, "completed"),
            Some("turn-worker"),
        ),
        Some("worker-amber"),
    );
    let sibling_failed = with_worker(
        with_turn(
            lifecycle("sibling-failed", 300, "failed"),
            Some("turn-sibling"),
        ),
        Some("worker-blue"),
    );
    let siblings = vec![completed_worker, sibling_failed];
    let reduction = reduce(&siblings);
    let worker = reduction
        .scope(&scope(
            SOURCE,
            SESSION,
            Some("worker-amber"),
            Some("turn-worker"),
        ))
        .expect("completed worker");
    assert!(
        worker
            .contradictions
            .iter()
            .all(|entry| { entry.kind != CompletionContradictionKind::FailedDelegatedWorker })
    );

    // An explicit delegated session relationship links a failed child session.
    let delegated_session = with_session(
        with_worker(
            with_turn(
                lifecycle("child-session-failed", 300, "failed"),
                Some("turn-child"),
            ),
            Some("worker-child"),
        ),
        OTHER_SESSION,
    );
    let relationship = with_session(
        with_worker(
            with_turn(
                base(
                    "delegated-relationship",
                    0,
                    200,
                    ObservationKind::Relationship {
                        relationship_kind: RelationshipKind::Delegated,
                        parent_session_id: SESSION.into(),
                    },
                ),
                None,
            ),
            None,
        ),
        OTHER_SESSION,
    );
    let rows = vec![parent_completed, delegated_session, relationship];
    let reduction = reduce(&rows);
    let parent = reduction.scope(&parent_scope).expect("relationship parent");
    let delegated = parent
        .contradictions
        .iter()
        .find(|entry| entry.kind == CompletionContradictionKind::FailedDelegatedWorker)
        .expect("delegated session contradiction");
    assert_eq!(
        delegated.worker_scope,
        Some(scope(
            SOURCE,
            OTHER_SESSION,
            Some("worker-child"),
            Some("turn-child")
        ))
    );
}

#[test]
fn intermittent_attempts_are_reported_from_recorded_evidence() {
    // Failed then passing retry in the same exact category with completion.
    let rows = vec![
        check("check-fail", 100, "test", "failed"),
        artifact_obs(
            "artifact-pass",
            110,
            Some(40),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 300, "completed"),
    ];
    let reduction = reduce(&rows);
    let scoped = reduction.scope(&default_scope()).expect("retry scope");
    assert_eq!(scoped.verdict, RevisionVerdict::PassedForRecordedRevision);
    let intermittent = scoped
        .contradictions
        .iter()
        .find(|entry| entry.kind == CompletionContradictionKind::IntermittentAttempts)
        .expect("intermittent check attempt");
    assert_eq!(
        intermittent.check.as_ref().map(|key| key.check.as_str()),
        Some("test")
    );
    assert!(
        intermittent
            .facts
            .iter()
            .any(|fact| fact.event_id == "check-fail")
    );
    assert!(
        intermittent
            .facts
            .iter()
            .any(|fact| fact.event_id == "check-pass")
    );
    assert!(
        scoped
            .contradictions
            .iter()
            .all(|entry| { entry.kind != CompletionContradictionKind::FailedCheck })
    );

    // Failed then completed lifecycle is an intermittent attempt too.
    let lifecycle_retry = vec![
        lifecycle_with_reason("failed-once", 100, "failed", "synthetic_failure"),
        lifecycle("running-again", 150, "running"),
        lifecycle("complete", 200, "completed"),
    ];
    let reduction = reduce(&lifecycle_retry);
    let scoped = reduction.scope(&default_scope()).expect("lifecycle retry");
    assert_eq!(scoped.verdict, RevisionVerdict::NoApplicableCheckRecorded);
    let intermittent = scoped
        .contradictions
        .iter()
        .find(|entry| entry.kind == CompletionContradictionKind::IntermittentAttempts)
        .expect("intermittent lifecycle");
    assert!(intermittent.check.is_none());
    assert!(
        intermittent
            .facts
            .iter()
            .any(|fact| fact.event_id == "failed-once")
    );
    assert!(
        intermittent
            .facts
            .iter()
            .any(|fact| fact.event_id == "complete")
    );
    assert!(
        scoped
            .contradictions
            .iter()
            .any(|entry| { entry.kind == CompletionContradictionKind::NoApplicableCheck })
    );

    // Different categories are not an intermittent retry of one check.
    let different_categories = vec![
        check("test-fail", 100, "test", "failed"),
        check("lint-pass", 200, "lint", "passed"),
        lifecycle("complete", 300, "completed"),
    ];
    let reduction = reduce(&different_categories);
    let scoped = reduction
        .scope(&default_scope())
        .expect("different category scope");
    assert!(
        scoped
            .contradictions
            .iter()
            .all(|entry| { entry.kind != CompletionContradictionKind::IntermittentAttempts })
    );
    assert!(
        scoped
            .contradictions
            .iter()
            .any(|entry| { entry.kind == CompletionContradictionKind::FailedCheck })
    );

    // Without a completion claim there is no completion contradiction.
    let not_completed = vec![
        check("test-fail", 100, "test", "failed"),
        check("test-pass", 200, "test", "passed"),
        lifecycle("still-running", 300, "running"),
    ];
    let reduction = reduce(&not_completed);
    let scoped = reduction.scope(&default_scope()).expect("running scope");
    assert!(scoped.contradictions.is_empty());
}

#[test]
fn partial_coverage_and_bounds_are_explicit() {
    // Truncated page downgrades positive exact proof but keeps chronology.
    let exact = vec![
        artifact_obs(
            "artifact-pass",
            100,
            Some(50),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce_truncated(&exact, true);
    let scoped = reduction.scope(&default_scope()).expect("truncated scope");
    assert_eq!(scoped.verification_status, VerificationStatus::Passed);
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert_eq!(
        scoped.checks[0].verdict,
        CheckRevisionVerdict::RevisionUnknown
    );
    assert!(scoped.checks[0].linked_artifact.is_some());
    assert!(scoped.coverage.page_truncated);
    assert!(scoped.coverage.is_partial());
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::PartialOutcomeCoverage)
    );

    // Artifact cap is bounded and marked; the latest artifact stays selected.
    let mut many_artifacts = Vec::new();
    for index in 0..(MAX_REVISION_ARTIFACTS_PER_SCOPE + 8) {
        let target = if index == MAX_REVISION_ARTIFACTS_PER_SCOPE + 7 {
            Some("check-pass")
        } else {
            None
        };
        many_artifacts.push(artifact_obs(
            &format!("artifact-{index:02}"),
            10 + index as u64,
            Some(100 + index),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            target,
        ));
    }
    many_artifacts.push(check("check-pass", 500, "test", "passed"));
    let reduction = reduce(&many_artifacts);
    let scoped = reduction.scope(&default_scope()).expect("artifact bound");
    assert_eq!(scoped.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    assert!(scoped.coverage.artifacts_truncated);
    assert!(scoped.coverage.is_partial());
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::ArtifactLimitReached)
    );
    assert_eq!(
        scoped
            .exact_selected_artifact
            .as_ref()
            .and_then(artifact_token),
        Some(known(100 + MAX_REVISION_ARTIFACTS_PER_SCOPE + 7).as_str())
    );

    // Link cap is bounded and marked.
    let mut many_links = Vec::new();
    for index in 0..(MAX_REVISION_LINKS_PER_SCOPE + 1) {
        many_links.push(artifact_obs(
            &format!("link-{index:02}"),
            10 + index as u64,
            Some(77),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ));
    }
    many_links.push(check("check-pass", 500, "test", "passed"));
    let reduction = reduce(&many_links);
    let scoped = reduction.scope(&default_scope()).expect("link bound");
    assert!(scoped.coverage.links_truncated);
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::LinkLimitReached)
    );
    assert_ne!(scoped.verdict, RevisionVerdict::PassedForRecordedRevision);

    // Contradiction and evidence-reference caps are bounded and marked.
    let mut many_failures = vec![lifecycle("complete", 500, "completed")];
    for index in 0..(MAX_REVISION_CONTRADICTIONS + 4) {
        many_failures.push(check(
            &format!("failure-{index:02}"),
            10 + index as u64,
            &format!("cat-{index:02}"),
            "failed",
        ));
    }
    let reduction = reduce(&many_failures);
    let scoped = reduction
        .scope(&default_scope())
        .expect("contradiction bound");
    assert_eq!(scoped.contradictions.len(), MAX_REVISION_CONTRADICTIONS);
    assert!(scoped.coverage.contradictions_truncated);
    assert!(scoped.coverage.evidence_refs_truncated);
    assert_eq!(scoped.evidence_refs.len(), MAX_REVISION_EVIDENCE_REFS);
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::ContradictionLimitReached)
    );
    assert!(
        scoped
            .coverage
            .has_gap(RevisionEvidenceGap::EvidenceReferenceLimitReached)
    );
}

#[test]
fn reviewer_acknowledgement_is_separate_and_never_changes_verification() {
    let exact_rows = vec![
        artifact_obs(
            "artifact-pass",
            100,
            Some(60),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let reduction = reduce(&exact_rows);
    let verification = reduction
        .scope(&default_scope())
        .expect("exact verification")
        .clone();
    assert_eq!(
        verification.verdict,
        RevisionVerdict::PassedForRecordedRevision
    );
    let acknowledgement = ReviewerAcknowledgement::for_verification(&verification);
    let applied = apply_reviewer_acknowledgement(&verification, Some(&acknowledgement));
    assert_eq!(applied.acknowledgement, AcknowledgementState::Acknowledged);
    assert_eq!(
        applied.verification, verification,
        "acknowledgement must never alter verification facts or status"
    );
    let unacknowledged = apply_reviewer_acknowledgement(&verification, None);
    assert_eq!(
        unacknowledged.acknowledgement,
        AcknowledgementState::NotAcknowledged
    );
    assert_eq!(unacknowledged.verification, verification);

    // Acknowledgement never upgrades an unknown or chronological verdict.
    let unknown_rows = vec![
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let unknown = reduce(&unknown_rows)
        .scope(&default_scope())
        .expect("unknown verification")
        .clone();
    assert_eq!(unknown.verdict, RevisionVerdict::RevisionOrCoverageUnknown);
    let unknown_ack = ReviewerAcknowledgement::for_verification(&unknown);
    let applied = apply_reviewer_acknowledgement(&unknown, Some(&unknown_ack));
    assert_eq!(applied.acknowledgement, AcknowledgementState::Acknowledged);
    assert_eq!(applied.verification, unknown);
    assert_eq!(
        applied.verification.verdict,
        RevisionVerdict::RevisionOrCoverageUnknown
    );

    let stale_rows = vec![
        check("check-pass", 100, "test", "passed"),
        edit("edit-after", 200),
        lifecycle("complete", 250, "completed"),
    ];
    let stale = reduce(&stale_rows)
        .scope(&default_scope())
        .expect("stale verification")
        .clone();
    let stale_ack = ReviewerAcknowledgement::for_verification(&stale);
    let applied = apply_reviewer_acknowledgement(&stale, Some(&stale_ack));
    assert_eq!(applied.verification, stale);
    assert_eq!(
        applied.verification.verdict,
        RevisionVerdict::PassedBeforeLaterChange
    );

    // Acknowledging another revision, scope or snapshot is stale, not applied.
    let mut wrong_artifact = acknowledgement.clone();
    if let Some(artifact) = wrong_artifact.artifact.as_mut() {
        artifact.revision = SummaryValue::Known(token(61));
    }
    let applied = apply_reviewer_acknowledgement(&verification, Some(&wrong_artifact));
    assert_eq!(
        applied.acknowledgement,
        AcknowledgementState::StaleAcknowledgement
    );
    assert_eq!(applied.verification, verification);

    let mut wrong_scope = acknowledgement.clone();
    wrong_scope.scope = scope(OTHER_SOURCE, SESSION, Some(WORKER), Some(TURN));
    let applied = apply_reviewer_acknowledgement(&verification, Some(&wrong_scope));
    assert_eq!(
        applied.acknowledgement,
        AcknowledgementState::StaleAcknowledgement
    );

    let mut wrong_snapshot = acknowledgement;
    wrong_snapshot.snapshot_id = Some(ReadSnapshot::from(99));
    let applied = apply_reviewer_acknowledgement(&verification, Some(&wrong_snapshot));
    assert_eq!(
        applied.acknowledgement,
        AcknowledgementState::StaleAcknowledgement
    );
    assert_eq!(applied.verification, verification);
}

#[derive(Clone)]
struct SyntheticEr08Plugin {
    source_id: ExtensionId,
    capability_id: ExtensionId,
    rows: Vec<RawObservation>,
}

impl ExtensionPlugin for SyntheticEr08Plugin {
    fn id(&self) -> ExtensionId {
        ExtensionId::parse("fixture.synthetic-er08").unwrap()
    }

    fn register(&self, kernel: &mut Kernel) -> Result<(), String> {
        kernel
            .register_harness(
                self.source_id.clone(),
                SyntheticEr08Harness {
                    rows: self.rows.clone(),
                },
            )
            .map_err(|error| error.to_string())?;
        kernel
            .register_capability(self.capability_id.clone(), ArtifactRevisionCapability)
            .map_err(|error| error.to_string())
    }
}

struct SyntheticEr08Harness {
    rows: Vec<RawObservation>,
}

impl Harness for SyntheticEr08Harness {
    fn poll(&mut self) -> Result<Vec<RawObservation>, String> {
        Ok(self.rows.clone())
    }
}

fn raw_identity(turn: Option<&str>, operation: Option<&str>) -> ObservationIdentity {
    let mut identity = ObservationIdentity::session(SESSION);
    identity.worker_id = Some(WORKER.into());
    identity.turn_id = turn.map(str::to_owned);
    identity.operation_id = operation.map(str::to_owned);
    identity
}

#[test]
fn synthetic_plugin_registration_path_reaches_reducer() {
    let source_id = ExtensionId::parse("harness.synthetic-er08-plugin").unwrap();
    let capability_id = ExtensionId::parse("capability.synthetic-er08-plugin").unwrap();
    let rows = vec![
        RawObservation {
            event_id: "check-pass".into(),
            revision: 0,
            identity: raw_identity(Some(TURN), Some(&op_for("check-pass"))),
            observed_at_unix_ns: 200,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        },
        RawObservation {
            event_id: "artifact-rev".into(),
            revision: 0,
            identity: raw_identity(Some(TURN), None),
            observed_at_unix_ns: 100,
            kind: ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: "workspace".into(),
                revision: ArtifactRevisionValue::Known(known(70)),
                origin: ObservationArtifactRevisionOrigin::ProducerDeclared,
                linked_fact: Some(ArtifactRevisionLink {
                    event_id: "check-pass".into(),
                    revision: 0,
                    operation_id: Some(op_for("check-pass")),
                }),
            }),
        },
        RawObservation {
            event_id: "complete".into(),
            revision: 0,
            identity: raw_identity(Some(TURN), None),
            observed_at_unix_ns: 250,
            kind: ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        },
    ];
    let plugin = SyntheticEr08Plugin {
        source_id: source_id.clone(),
        capability_id: capability_id.clone(),
        rows,
    };
    let mut kernel = Kernel::new();
    kernel
        .register_plugin(plugin)
        .expect("configured synthetic plugin registers through normal path");
    let snapshot = kernel.refresh();
    assert!(snapshot.failures.is_empty(), "{:?}", snapshot.failures);
    assert_eq!(snapshot.observations.len(), 3);
    let metrics = snapshot
        .metrics
        .get(&capability_id)
        .expect("artifact capability metric rows");
    let exact_links = metrics
        .iter()
        .find(|row| row.label == "Exact recorded links")
        .map(|row| row.value.as_str());
    assert_eq!(exact_links, Some("1"));

    let reduction = reduce_revision_verification(&snapshot.observations, None, false);
    let scoped = reduction
        .scope(&scope(
            source_id.as_str(),
            SESSION,
            Some(WORKER),
            Some(TURN),
        ))
        .expect("synthetic plugin scope reaches reducer");
    assert_eq!(scoped.verdict, RevisionVerdict::PassedForRecordedRevision);
    assert_eq!(scoped.checks.len(), 1);
    assert_eq!(
        scoped
            .exact_selected_artifact
            .as_ref()
            .and_then(artifact_token),
        Some(known(70).as_str())
    );
}

#[test]
fn separated_projection_entrypoint_matches_observation_reduction() {
    let rows = vec![
        artifact_obs(
            "artifact-pass",
            100,
            Some(80),
            ObservationArtifactRevisionOrigin::ProducerDeclared,
            Some("check-pass"),
        ),
        check("check-pass", 200, "test", "passed"),
        lifecycle("complete", 250, "completed"),
    ];
    let refs: Vec<&Observation> = rows.iter().collect();
    let snapshot = Some(ReadSnapshot::from(SNAPSHOT));
    let outcomes = reduce_verification_outcomes(&refs, snapshot, false);
    let artifacts = project_artifact_revisions(&rows, snapshot);
    let projected = reduce_revision_verification_from_projection(&outcomes, &artifacts);
    let direct = reduce(&rows);
    assert_eq!(projected, direct);
    assert_eq!(
        projected.verdict(&default_scope()),
        Some(RevisionVerdict::PassedForRecordedRevision)
    );
}
