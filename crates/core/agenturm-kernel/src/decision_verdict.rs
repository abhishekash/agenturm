//! Pure provider-neutral decision verdict projection for one exact owner.
//!
//! This module adapts the existing [`crate::revision_verification`] and
//! [`crate::work_summary`] contracts into separate lifecycle and check facts:
//!
//! - the recorded agent lifecycle (`WorkSummary::outcome` or a confirmed turn
//!   outcome) is carried independently from every check result;
//! - checks stay scoped to one exact source/session/worker/turn owner and are
//!   only associated with the reviewed artifact revision when an explicit
//!   source-recorded link names that same artifact kind and known revision;
//! - exact artifact association (`DecisionArtifactBinding`) and chronological
//!   ordering (`DecisionCheckChronology`) are separate axes: a source-linked
//!   check can still be stale after a later reported edit, and a timing-only
//!   check can be current without ever being labeled as run against the
//!   reviewed revision;
//! - no verdict is a global "verified" label and none attests to a current
//!   worktree, an independent run or a release. A recorded check pass describes
//!   retained evidence only.
//!
//! Important distinctions kept explicit:
//! - passing checks recorded strictly after the latest recorded edit;
//! - passing checks followed by a later reported edit;
//! - passing checks followed by a later failure (failing check or recorded
//!   lifecycle failure);
//! - checks whose ordering is unknown because timestamps are missing or tied;
//! - a complete capture with no checks;
//! - unsupported check capture;
//! - truncated/partial capture;
//! - source-only claims and capture coverage never leak into a session/worker
//!   owner, and sibling workers never validate one another.

use std::collections::{BTreeMap, BTreeSet};

use crate::evidence_contracts::{
    ArtifactRevision, CaptureClass, CaptureCoverage, CaptureState, EvidenceReference,
    EvidenceReferenceKind, EvidenceReferenceRole, MAX_REVIEW_EVIDENCE_REFS, fact_scope,
};
use crate::revision_verification::{
    RevisionCheckAssessment, RevisionLinkState, RevisionVerificationReduction,
    ScopedRevisionVerification, reduce_revision_verification,
};
use crate::verification_outcome::{
    CheckScopeKey, FailureKind, OutcomeScopeKey, ScopedVerificationOutcome,
    VerificationOutcomeReduction, reduce_verification_outcomes,
};
use crate::work_summary::{
    CheckFact, CheckResult, CoverageReason, CoverageState, FactRef, MAX_WORK_SUMMARY_CHANGES,
    MAX_WORK_SUMMARY_CHECKS, OutcomeState, OutcomeSummary, SummaryValue, WorkSummary,
};
use crate::{Observation, ReadSnapshot};

/// Maximum checks retained in one owner verdict.
pub const MAX_DECISION_CHECKS: usize = MAX_WORK_SUMMARY_CHECKS;
/// Maximum reported changes retained in one owner verdict.
pub const MAX_DECISION_CHANGES: usize = MAX_WORK_SUMMARY_CHANGES;
/// Maximum evidence references retained in one owner verdict.
pub const MAX_DECISION_EVIDENCE_REFS: usize = MAX_REVIEW_EVIDENCE_REFS;

/// How a check fact associates with the reviewed artifact revision.
///
/// This is independent from chronological ordering. Only [`Self::SourceLinked`]
/// may be described as a check run against the reviewed revision; it still
/// describes retained recorded linkage, never a worktree attestation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum DecisionArtifactBinding {
    /// An explicit recorded source link names the same artifact kind and known
    /// revision selected for this exact owner.
    SourceLinked,
    /// An explicit recorded link exists but does not name the known reviewed
    /// revision (a different revision/kind, or the reviewed revision is not
    /// known).
    OtherRevision,
    /// Link evidence exists but is conflicting, inferred, withheld, unknown or
    /// otherwise non-exact. It is never an exact association.
    Conflicting,
    /// No recorded artifact link exists; only a recorded chronological
    /// relationship in the same owner between the check and the reviewed
    /// revision observation is available.
    TimingOnly,
    /// No recorded artifact link and no usable chronological association.
    Absent,
}

impl DecisionArtifactBinding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceLinked => "source_linked",
            Self::OtherRevision => "other_revision",
            Self::Conflicting => "conflicting",
            Self::TimingOnly => "timing_only",
            Self::Absent => "absent",
        }
    }

    /// True only for an explicit source-recorded link to the exact reviewed
    /// artifact kind and known revision.
    pub fn is_run_against_reviewed_revision(self) -> bool {
        matches!(self, Self::SourceLinked)
    }
}

/// Chronological relationship of one check to later changes and failures in
/// the same exact owner. This is independent from artifact association.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum DecisionCheckChronology {
    /// Passing result with known ordering after every recorded compatible
    /// change and with no later failure (zero recorded changes is included).
    PassAfterChange,
    /// Passing result followed by a reported edit/change strictly later than
    /// the check. The pass is stale for the current recorded change set.
    LaterReportedEdit,
    /// Passing result followed by a later failure (failing check or recorded
    /// lifecycle failure) strictly later than the check.
    LaterFailure,
    /// Latest recorded result is a failure.
    Failed,
    /// Result or chronological ordering is unknown (missing timestamp, tie or
    /// unknown check result).
    UnknownOrdering,
}

impl DecisionCheckChronology {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PassAfterChange => "pass_after_change",
            Self::LaterReportedEdit => "later_reported_edit",
            Self::LaterFailure => "later_failure",
            Self::Failed => "failed",
            Self::UnknownOrdering => "unknown_ordering",
        }
    }
}

/// Closed check-level decision state for one owner. It deliberately has no
/// global "verified" variant.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum DecisionVerificationState {
    /// Latest checks passed with known ordering after recorded changes and no
    /// later failure; association is reported separately per check.
    PassAfterChange,
    /// A passing check was followed by a later reported edit/change.
    LaterReportedEdit,
    /// A passing check was followed by a later failure.
    LaterFailure,
    /// The latest recorded check result failed without a known earlier pass.
    FailedCheck,
    /// Ordering or result cannot be established (missing time or tie).
    UnknownOrdering,
    /// Complete check capture recorded no check.
    NoChecks,
    /// Check capture is explicitly unsupported by the source.
    ChecksUnsupported,
    /// Check capture is partial, truncated or otherwise incomplete.
    TruncatedCapture,
}

impl DecisionVerificationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PassAfterChange => "pass_after_change",
            Self::LaterReportedEdit => "later_reported_edit",
            Self::LaterFailure => "later_failure",
            Self::FailedCheck => "failed_check",
            Self::UnknownOrdering => "unknown_ordering",
            Self::NoChecks => "no_checks",
            Self::ChecksUnsupported => "checks_unsupported",
            Self::TruncatedCapture => "truncated_capture",
        }
    }
}

/// One bounded check fact scoped to its exact owner with separate artifact
/// association and chronological ordering.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCheck {
    pub key: CheckScopeKey,
    pub result: CheckResult,
    pub fact: FactRef,
    pub binding: DecisionArtifactBinding,
    pub chronology: DecisionCheckChronology,
    /// True when a later reported change invalidated this passing check.
    pub stale: bool,
    /// True when a change/failure timestamp is missing or tied with this check.
    pub ordering_unknown: bool,
    /// Compatible recorded changes strictly after this check.
    pub changes_after: Vec<FactRef>,
    /// Failures (failing checks or lifecycle failures) strictly after this check.
    pub failures_after: Vec<FactRef>,
    /// Exact recorded linked artifact present only for exact source links.
    pub linked_artifact: Option<ArtifactRevision>,
    /// True only when an explicit recorded link matches the exact reviewed
    /// artifact kind and known revision.
    pub matches_reviewed_revision: bool,
}

impl DecisionCheck {
    /// True only for a source-linked check that names the exact reviewed
    /// artifact kind and known revision. Chronology stays independent.
    pub fn is_run_against_reviewed_revision(&self) -> bool {
        self.binding == DecisionArtifactBinding::SourceLinked && self.matches_reviewed_revision
    }
}

/// Independent verification facts for one exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionVerification {
    pub state: DecisionVerificationState,
    /// Latest visible check per category, sorted by category.
    pub latest_checks: Vec<DecisionCheck>,
    /// All visible checks retained for this owner before latest-per-category
    /// selection, bounded by [`MAX_DECISION_CHECKS`].
    pub checks: Vec<DecisionCheck>,
    /// Latest recorded artifact revision observation for this exact owner.
    pub selected_artifact: Option<ArtifactRevision>,
    /// Selected artifact only when recorded with an explicit known token.
    pub exact_selected_artifact: Option<ArtifactRevision>,
}

/// Explicit bounded coverage for one decision verdict. Incomplete coverage is
/// never collapsed into "no checks" or a clean pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCoverage {
    pub page_truncated: bool,
    /// Original recorded summary coverage state when a summary was supplied.
    pub summary_coverage: Option<CoverageState>,
    pub summary_incomplete: bool,
    pub checks_truncated: bool,
    pub changes_truncated: bool,
    pub revision_coverage_partial: bool,
    /// Aggregated `Checks` capture class state for this exact owner, when
    /// explicit capture coverage was supplied.
    pub checks_capture: Option<CaptureState>,
    pub evidence_refs_truncated: bool,
}

impl DecisionCoverage {
    pub fn is_complete(&self) -> bool {
        !self.page_truncated
            && !self.summary_incomplete
            && !self.checks_truncated
            && !self.changes_truncated
            && !self.revision_coverage_partial
            && self
                .checks_capture
                .is_none_or(|state| state == CaptureState::Captured)
            && !self.evidence_refs_truncated
    }

    pub fn is_partial(&self) -> bool {
        !self.is_complete()
    }
}

/// Independent lifecycle and verification decision facts for one exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionVerdict {
    pub scope: OutcomeScopeKey,
    pub snapshot_id: Option<ReadSnapshot>,
    /// Recorded lifecycle outcome only. Never derived from check facts.
    pub lifecycle: SummaryValue<OutcomeSummary>,
    pub verification: DecisionVerification,
    pub evidence_refs: Vec<EvidenceReference>,
    pub coverage: DecisionCoverage,
    pub first_observed_at_unix_ns: u64,
    pub last_observed_at_unix_ns: u64,
}

/// Whole-input reduction of decision verdicts keyed by exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionVerdictReduction {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub verdicts: Vec<DecisionVerdict>,
    /// Summary/verification facts rejected because their exact scope did not
    /// match the owner they were supplied under.
    pub ignored_invalid_facts: usize,
    /// Capture coverage entries ignored because they were source-only, invalid
    /// or unattached to a session owner.
    pub ignored_capture_scopes: usize,
}

impl DecisionVerdictReduction {
    pub fn scope(&self, scope: &OutcomeScopeKey) -> Option<&DecisionVerdict> {
        self.verdicts.iter().find(|entry| &entry.scope == scope)
    }

    pub fn verdict(&self, scope: &OutcomeScopeKey) -> Option<&DecisionVerdict> {
        self.scope(scope)
    }
}

/// Adapt an existing revision-verification reduction and work summaries into
/// independent lifecycle and check facts per exact owner.
pub fn project_decision_verdicts(
    verification: &RevisionVerificationReduction,
    summaries: &[WorkSummary],
    capture: &[CaptureCoverage],
    page_truncated: bool,
) -> DecisionVerdictReduction {
    reduce_with_parts(verification, None, summaries, capture, page_truncated)
}

/// Observation convenience entrypoint: reduce admitted observations through
/// the existing verification reducers and project decision verdicts. Only the
/// focused verification observations contribute; unrelated tool/command facts
/// are not promoted into checks, edits or failures.
pub fn reduce_decision_verdicts(
    evidence: &[Observation],
    summaries: &[WorkSummary],
    capture: &[CaptureCoverage],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> DecisionVerdictReduction {
    let refs: Vec<&Observation> = evidence.iter().collect();
    let outcomes = reduce_verification_outcomes(&refs, snapshot_id, page_truncated);
    let verification = reduce_revision_verification(evidence, snapshot_id, page_truncated);
    reduce_with_parts(
        &verification,
        Some(&outcomes),
        summaries,
        capture,
        page_truncated,
    )
}

fn reduce_with_parts(
    verification: &RevisionVerificationReduction,
    outcomes: Option<&VerificationOutcomeReduction>,
    summaries: &[WorkSummary],
    capture: &[CaptureCoverage],
    page_truncated: bool,
) -> DecisionVerdictReduction {
    let mut ignored_invalid_facts = 0_usize;
    let mut ignored_capture_scopes = 0_usize;

    let mut summary_map: BTreeMap<OutcomeScopeKey, Vec<&WorkSummary>> = BTreeMap::new();
    for summary in summaries {
        match summary_scope(summary) {
            Some(scope) => summary_map.entry(scope).or_default().push(summary),
            None => ignored_invalid_facts += 1,
        }
    }

    let mut verification_map: BTreeMap<&OutcomeScopeKey, &ScopedRevisionVerification> =
        BTreeMap::new();
    for scoped in &verification.scopes {
        verification_map.insert(&scoped.scope, scoped);
    }

    let mut outcome_map: BTreeMap<&OutcomeScopeKey, &ScopedVerificationOutcome> = BTreeMap::new();
    if let Some(outcomes) = outcomes {
        for scoped in &outcomes.scopes {
            outcome_map.insert(&scoped.scope, scoped);
        }
    }

    let mut capture_map: BTreeMap<OutcomeScopeKey, Vec<&CaptureCoverage>> = BTreeMap::new();
    for entry in capture {
        if !entry.is_valid() {
            ignored_capture_scopes += 1;
            continue;
        }
        match entry.scope.outcome_scope() {
            Some(scope) => capture_map.entry(scope).or_default().push(entry),
            None => ignored_capture_scopes += 1,
        }
    }

    let mut scopes: BTreeSet<OutcomeScopeKey> = BTreeSet::new();
    scopes.extend(summary_map.keys().cloned());
    scopes.extend(verification_map.keys().map(|scope| (*scope).clone()));
    scopes.extend(outcome_map.keys().map(|scope| (*scope).clone()));
    scopes.extend(capture_map.keys().cloned());

    let effective_page_truncated = page_truncated
        || verification.page_truncated
        || outcomes.is_some_and(|outcomes| outcomes.page_truncated);

    let verdicts = scopes
        .into_iter()
        .map(|scope| {
            let scoped_summaries = summary_map.get(&scope).map_or(&[][..], Vec::as_slice);
            let scoped_capture = capture_map.get(&scope).map_or(&[][..], Vec::as_slice);
            build_verdict(
                scope.clone(),
                verification_map.get(&scope).copied(),
                outcome_map.get(&scope).copied(),
                scoped_summaries,
                scoped_capture,
                effective_page_truncated,
                &mut ignored_invalid_facts,
            )
        })
        .collect();

    DecisionVerdictReduction {
        snapshot_id: verification.snapshot_id,
        page_truncated: effective_page_truncated,
        verdicts,
        ignored_invalid_facts,
        ignored_capture_scopes,
    }
}

fn summary_scope(summary: &WorkSummary) -> Option<OutcomeScopeKey> {
    let session_id = summary.scope.source_session.session_id.as_str();
    if session_id.is_empty() {
        return None;
    }
    let turn_worker = summary.scope.turn_worker.as_ref();
    Some(OutcomeScopeKey {
        source_id: summary.scope.source_session.source_id.clone(),
        session_id: session_id.to_owned(),
        worker_id: clean_optional(turn_worker.and_then(|key| key.worker_id.as_deref())),
        turn_id: clean_optional(turn_worker.and_then(|key| key.turn_id.as_deref())),
    })
}

#[derive(Clone)]
struct CheckDraft {
    key: CheckScopeKey,
    result: CheckResult,
    fact: FactRef,
    assessment: Option<RevisionCheckAssessment>,
}

fn build_verdict(
    scope: OutcomeScopeKey,
    verification: Option<&ScopedRevisionVerification>,
    outcome_scope: Option<&ScopedVerificationOutcome>,
    summaries: &[&WorkSummary],
    captures: &[&CaptureCoverage],
    page_truncated_global: bool,
    ignored_invalid_facts: &mut usize,
) -> DecisionVerdict {
    let mut snapshot_id: Option<ReadSnapshot> = verification.and_then(|entry| entry.snapshot_id);
    let mut lifecycle_candidates: Vec<SummaryValue<OutcomeSummary>> = Vec::new();
    let mut summary_coverage: Option<CoverageState> = None;
    let mut summary_incomplete = false;
    let mut checks_truncated = false;
    let mut changes_truncated = false;
    let mut revision_coverage_partial = false;
    let mut checks: Vec<CheckDraft> = Vec::new();
    let mut changes: Vec<FactRef> = Vec::new();
    let mut failures: Vec<FactRef> = Vec::new();

    for summary in summaries {
        snapshot_id = snapshot_id.or(summary.scope.snapshot_id);
        summary_coverage = Some(match (summary_coverage, summary.evidence_coverage.state) {
            (None, state) => state,
            (Some(current), state) => combine_coverage(current, state),
        });
        if summary.evidence_coverage.page_truncated
            || summary.evidence_coverage.collection_truncated
            || summary.evidence_coverage.state != CoverageState::Complete
            || matches!(summary.verification, SummaryValue::Partial(_))
        {
            summary_incomplete = true;
        }
        if summary.evidence_coverage.reasons.iter().any(|reason| {
            matches!(
                reason,
                CoverageReason::EarlierObservationsOmitted | CoverageReason::CollectionLimitReached
            )
        }) {
            summary_incomplete = true;
        }

        match &summary.outcome {
            SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) => {
                if fact_scope(&outcome.fact) == Some(scope.clone()) {
                    let recorded = OutcomeSummary {
                        state: outcome.state,
                        reason_code: outcome.reason_code.clone(),
                        fact: outcome.fact.clone(),
                    };
                    lifecycle_candidates.push(match summary.outcome {
                        SummaryValue::Known(_) => SummaryValue::Known(recorded),
                        _ => SummaryValue::Partial(recorded),
                    });
                } else {
                    *ignored_invalid_facts += 1;
                }
            }
            other => lifecycle_candidates.push(other.clone()),
        }

        if let Some((verification_checks, truncated)) = summary_verification_checks(summary) {
            checks_truncated |= truncated;
            for check in verification_checks {
                if !valid_check_category(&check.category)
                    || fact_scope(&check.fact) != Some(scope.clone())
                {
                    *ignored_invalid_facts += 1;
                    continue;
                }
                add_check(
                    &mut checks,
                    CheckDraft {
                        key: CheckScopeKey {
                            scope: scope.clone(),
                            check: check.category.clone(),
                        },
                        result: check.result,
                        fact: check.fact.clone(),
                        assessment: None,
                    },
                );
            }
        }

        if let Some((reported_changes, truncated)) = summary_changes(summary) {
            changes_truncated |= truncated;
            for record in reported_changes {
                if !matches!(
                    record.evidence,
                    crate::work_summary::ChangeEvidence::ReportedEdit
                        | crate::work_summary::ChangeEvidence::ReportedTarget
                ) {
                    continue;
                }
                if fact_scope(&record.fact) == Some(scope.clone()) {
                    push_change(&mut changes, &record.fact);
                } else {
                    *ignored_invalid_facts += 1;
                }
            }
        }
    }

    let (selected_artifact, exact_selected_artifact) = match verification {
        Some(verification) => {
            let selected = verification
                .selected_artifact
                .clone()
                .filter(|artifact| artifact.scope() == Some(scope.clone()));
            let exact = verification
                .exact_selected_artifact
                .clone()
                .filter(|artifact| artifact.scope() == Some(scope.clone()));
            (selected, exact)
        }
        None => (None, None),
    };

    if let Some(verification) = verification {
        if verification.coverage.is_partial() {
            revision_coverage_partial = true;
        }
        for assessment in &verification.checks {
            if assessment.key.scope != scope {
                continue;
            }
            if !valid_check_category(&assessment.key.check)
                || fact_scope(&assessment.fact) != Some(scope.clone())
            {
                *ignored_invalid_facts += 1;
                continue;
            }
            for change in &assessment.changes_after {
                if fact_scope(change) == Some(scope.clone()) {
                    push_change(&mut changes, change);
                } else {
                    *ignored_invalid_facts += 1;
                }
            }
            if let Some(existing) = checks.iter_mut().find(|draft| {
                draft.key.check == assessment.key.check
                    && same_fact_identity(&draft.fact, &assessment.fact)
            }) {
                if existing.assessment.is_none() {
                    existing.assessment = Some(assessment.clone());
                }
            } else {
                checks.push(CheckDraft {
                    key: assessment.key.clone(),
                    result: assessment.result,
                    fact: assessment.fact.clone(),
                    assessment: Some(assessment.clone()),
                });
            }
        }
        if let Some(outcome) = &verification.outcome {
            if fact_scope(&outcome.fact) == Some(scope.clone()) {
                if matches!(
                    outcome.state,
                    OutcomeState::Failed | OutcomeState::Interrupted
                ) {
                    push_failure(&mut failures, &outcome.fact);
                }
            } else {
                *ignored_invalid_facts += 1;
            }
        }
        for contradiction in &verification.contradictions {
            if contradiction.kind
                == crate::revision_verification::CompletionContradictionKind::FailedCheck
            {
                for fact in &contradiction.facts {
                    if fact_scope(fact) == Some(scope.clone()) {
                        push_failure(&mut failures, fact);
                    }
                }
            }
        }
    }

    if let Some(outcome_scope) = outcome_scope {
        if outcome_scope.coverage.state != CoverageState::Complete
            || outcome_scope.coverage.page_truncated
            || outcome_scope.coverage.checks_truncated
            || outcome_scope.coverage.changes_after_checks_truncated
        {
            revision_coverage_partial = true;
        }
        checks_truncated |= outcome_scope.coverage.checks_truncated;
        changes_truncated |= outcome_scope.coverage.changes_after_checks_truncated;
        for check in &outcome_scope.checks {
            if !valid_check_category(&check.category)
                || fact_scope(&check.fact) != Some(scope.clone())
            {
                *ignored_invalid_facts += 1;
                continue;
            }
            if let Some(existing) = checks.iter_mut().find(|draft| {
                draft.key.check == check.category && same_fact_identity(&draft.fact, &check.fact)
            }) {
                existing.result = check.result;
            } else {
                add_check(
                    &mut checks,
                    CheckDraft {
                        key: CheckScopeKey {
                            scope: scope.clone(),
                            check: check.category.clone(),
                        },
                        result: check.result,
                        fact: check.fact.clone(),
                        assessment: None,
                    },
                );
            }
        }
        for paired in &outcome_scope.changes_after_checks {
            if fact_scope(&paired.change) == Some(scope.clone()) {
                push_change(&mut changes, &paired.change);
            } else {
                *ignored_invalid_facts += 1;
            }
        }
        if let Some(outcome) = &outcome_scope.outcome {
            if fact_scope(&outcome.fact) == Some(scope.clone()) {
                if matches!(
                    outcome.state,
                    OutcomeState::Failed | OutcomeState::Interrupted
                ) {
                    push_failure(&mut failures, &outcome.fact);
                }
            } else {
                *ignored_invalid_facts += 1;
            }
        }
        for failure in &outcome_scope.failures {
            if !matches!(
                failure.kind,
                FailureKind::CheckFailed | FailureKind::TurnFailed | FailureKind::TurnInterrupted
            ) {
                continue;
            }
            if fact_scope(&failure.fact) == Some(scope.clone()) {
                push_failure(&mut failures, &failure.fact);
            } else {
                *ignored_invalid_facts += 1;
            }
        }
    }

    let lifecycle = choose_lifecycle(
        lifecycle_candidates,
        verification,
        outcome_scope,
        &scope,
        ignored_invalid_facts,
    );

    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = &lifecycle
        && matches!(
            outcome.state,
            OutcomeState::Failed | OutcomeState::Interrupted
        )
        && fact_scope(&outcome.fact) == Some(scope.clone())
    {
        push_failure(&mut failures, &outcome.fact);
    }

    if checks.len() > MAX_DECISION_CHECKS {
        checks.sort_by(|left, right| fact_order(&left.fact).cmp(&fact_order(&right.fact)));
        let drop_count = checks.len() - MAX_DECISION_CHECKS;
        checks.drain(..drop_count);
        checks_truncated = true;
    }
    if changes.len() > MAX_DECISION_CHANGES {
        changes.sort_by(|left, right| fact_order(left).cmp(&fact_order(right)));
        let drop_count = changes.len() - MAX_DECISION_CHANGES;
        changes.drain(..drop_count);
        changes_truncated = true;
    }
    changes.sort_by(|left, right| fact_order(left).cmp(&fact_order(right)));
    failures.sort_by(|left, right| fact_order(left).cmp(&fact_order(right)));

    for draft in &checks {
        if draft.result == CheckResult::Failed {
            push_failure(&mut failures, &draft.fact);
        }
    }

    let mut decision_checks: Vec<DecisionCheck> = checks
        .iter()
        .map(|draft| {
            build_decision_check(
                draft,
                &scope,
                &changes,
                &failures,
                exact_selected_artifact.as_ref(),
            )
        })
        .collect();
    decision_checks.sort_by(|left, right| {
        left.key
            .check
            .cmp(&right.key.check)
            .then_with(|| fact_order(&left.fact).cmp(&fact_order(&right.fact)))
    });

    let (checks_capture, capture_unsupported, capture_incomplete) =
        aggregate_capture(captures, &scope);
    if capture_incomplete {
        // reflected in state below; coverage field carries exact state
    }

    let mut ambiguous_latest = false;
    let latest_checks = latest_checks_per_category(&decision_checks, &mut ambiguous_latest);

    let truncated_for_checks = page_truncated_global
        || summary_incomplete
        || checks_truncated
        || changes_truncated
        || revision_coverage_partial
        || capture_incomplete
        || capture_unsupported;
    let state = decision_verification_state(
        &decision_checks,
        &latest_checks,
        ambiguous_latest,
        capture_unsupported,
        truncated_for_checks,
    );

    let verification_decision = DecisionVerification {
        state,
        latest_checks,
        checks: decision_checks.clone(),
        selected_artifact,
        exact_selected_artifact,
    };

    let mut coverage = DecisionCoverage {
        page_truncated: page_truncated_global,
        summary_coverage,
        summary_incomplete,
        checks_truncated,
        changes_truncated,
        revision_coverage_partial,
        checks_capture,
        evidence_refs_truncated: false,
    };

    let evidence_refs = collect_evidence_refs(
        &scope,
        &lifecycle,
        &verification_decision,
        &changes,
        &failures,
        &mut coverage.evidence_refs_truncated,
        ignored_invalid_facts,
    );

    let (first_observed_at_unix_ns, last_observed_at_unix_ns) = observed_range(
        verification,
        &lifecycle,
        &decision_checks,
        &changes,
        &failures,
    );

    DecisionVerdict {
        scope,
        snapshot_id,
        lifecycle,
        verification: verification_decision,
        evidence_refs,
        coverage,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
    }
}

fn choose_lifecycle(
    candidates: Vec<SummaryValue<OutcomeSummary>>,
    verification: Option<&ScopedRevisionVerification>,
    outcome_scope: Option<&ScopedVerificationOutcome>,
    scope: &OutcomeScopeKey,
    ignored_invalid_facts: &mut usize,
) -> SummaryValue<OutcomeSummary> {
    let mut known: Option<(SummaryValue<OutcomeSummary>, FactRef)> = None;
    let mut fallback: Option<SummaryValue<OutcomeSummary>> = None;
    for candidate in candidates {
        match &candidate {
            SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) => {
                if fact_scope(&outcome.fact) != Some(scope.clone()) {
                    *ignored_invalid_facts += 1;
                    continue;
                }
                let replace = match &known {
                    None => true,
                    Some((_, current)) => fact_order(&outcome.fact) > fact_order(current),
                };
                if replace {
                    known = Some((candidate.clone(), outcome.fact.clone()));
                }
            }
            other => {
                if fallback.is_none() {
                    fallback = Some(other.clone());
                }
            }
        }
    }
    if let Some((value, _)) = known {
        return value;
    }

    let mut from_verification = None;
    if let Some(verification) = verification
        && let Some(outcome) = &verification.outcome
    {
        if fact_scope(&outcome.fact) == Some(scope.clone()) {
            from_verification = Some(OutcomeSummary {
                state: outcome.state,
                reason_code: outcome.reason_code.clone(),
                fact: outcome.fact.clone(),
            });
        } else {
            *ignored_invalid_facts += 1;
        }
    }
    if from_verification.is_none()
        && let Some(outcome_scope) = outcome_scope
        && let Some(outcome) = &outcome_scope.outcome
    {
        if fact_scope(&outcome.fact) == Some(scope.clone()) {
            from_verification = Some(OutcomeSummary {
                state: outcome.state,
                reason_code: outcome.reason_code.clone(),
                fact: outcome.fact.clone(),
            });
        } else {
            *ignored_invalid_facts += 1;
        }
    }
    match from_verification {
        Some(outcome) => SummaryValue::Known(outcome),
        None => fallback.unwrap_or(SummaryValue::Unknown),
    }
}

fn combine_coverage(left: CoverageState, right: CoverageState) -> CoverageState {
    if left == CoverageState::Complete && right == CoverageState::Complete {
        CoverageState::Complete
    } else if left == CoverageState::Withheld || right == CoverageState::Withheld {
        CoverageState::Withheld
    } else if left == CoverageState::Partial || right == CoverageState::Partial {
        CoverageState::Partial
    } else if left == CoverageState::Unknown || right == CoverageState::Unknown {
        CoverageState::Unknown
    } else {
        CoverageState::NotApplicable
    }
}

fn summary_verification_checks(summary: &WorkSummary) -> Option<(Vec<CheckFact>, bool)> {
    match &summary.verification {
        SummaryValue::Known(verification) | SummaryValue::Partial(verification) => Some((
            verification.checks.clone(),
            verification.checks_truncated
                || matches!(&summary.verification, SummaryValue::Partial(_)),
        )),
        _ => None,
    }
}

fn summary_changes(
    summary: &WorkSummary,
) -> Option<(Vec<crate::work_summary::ReportedChangeFact>, bool)> {
    match &summary.reported_changes {
        SummaryValue::Known(changes) | SummaryValue::Partial(changes) => Some((
            changes.records.clone(),
            changes.records_truncated
                || matches!(&summary.reported_changes, SummaryValue::Partial(_)),
        )),
        _ => None,
    }
}

fn valid_check_category(category: &str) -> bool {
    !category.is_empty() && !category.chars().any(char::is_control)
}

fn add_check(checks: &mut Vec<CheckDraft>, draft: CheckDraft) {
    if checks.iter().any(|existing| {
        existing.key.check == draft.key.check && same_fact_identity(&existing.fact, &draft.fact)
    }) {
        return;
    }
    checks.push(draft);
}

fn push_change(changes: &mut Vec<FactRef>, fact: &FactRef) {
    if !changes
        .iter()
        .any(|existing| same_fact_identity(existing, fact))
    {
        changes.push(fact.clone());
    }
}

fn push_failure(failures: &mut Vec<FactRef>, fact: &FactRef) {
    if !failures
        .iter()
        .any(|existing| same_fact_identity(existing, fact))
    {
        failures.push(fact.clone());
    }
}

fn build_decision_check(
    draft: &CheckDraft,
    scope: &OutcomeScopeKey,
    changes: &[FactRef],
    failures: &[FactRef],
    exact_selected_artifact: Option<&ArtifactRevision>,
) -> DecisionCheck {
    let assessment = draft.assessment.as_ref();
    let (binding, linked_artifact, matches_reviewed_revision) = if let Some(assessment) = assessment
    {
        let linked = assessment.linked_artifact.clone();
        let matches = assessment.matches_selected_artifact
            && exact_selected_artifact.is_some_and(|selected| {
                linked
                    .as_ref()
                    .is_some_and(|artifact| artifact.same_revision(selected))
            });
        let binding = match assessment.link_state {
            RevisionLinkState::Exact if matches => DecisionArtifactBinding::SourceLinked,
            RevisionLinkState::Exact => DecisionArtifactBinding::OtherRevision,
            RevisionLinkState::Conflicting | RevisionLinkState::NonExact => {
                DecisionArtifactBinding::Conflicting
            }
            RevisionLinkState::Missing => {
                if timing_only_possible(&draft.fact, exact_selected_artifact) {
                    DecisionArtifactBinding::TimingOnly
                } else {
                    DecisionArtifactBinding::Absent
                }
            }
        };
        (
            binding,
            linked,
            matches || binding == DecisionArtifactBinding::SourceLinked,
        )
    } else if timing_only_possible(&draft.fact, exact_selected_artifact) {
        (DecisionArtifactBinding::TimingOnly, None, false)
    } else {
        (DecisionArtifactBinding::Absent, None, false)
    };
    let matches_reviewed_revision =
        matches_reviewed_revision && binding == DecisionArtifactBinding::SourceLinked;

    let mut changes_after: Vec<FactRef> = Vec::new();
    let mut failures_after: Vec<FactRef> = Vec::new();
    let mut ordering_unknown = false;
    let mut legacy_stale = false;
    if let Some(assessment) = assessment {
        ordering_unknown |= assessment.ordering_unknown;
        legacy_stale |= assessment.stale;
        for change in &assessment.changes_after {
            if fact_scope(change) == Some(scope.clone()) {
                push_change(&mut changes_after, change);
            }
        }
    }

    let check_time = fact_time(&draft.fact);
    match draft.result {
        CheckResult::Failed => {}
        CheckResult::Unknown => {
            ordering_unknown = true;
        }
        CheckResult::Passed => match check_time {
            None => ordering_unknown = true,
            Some(check_at) => {
                for change in changes {
                    match fact_time(change) {
                        None => ordering_unknown = true,
                        Some(change_at) if change_at == check_at => ordering_unknown = true,
                        Some(change_at) if change_at > check_at => {
                            push_change(&mut changes_after, change);
                        }
                        _ => {}
                    }
                }
                for failure in failures {
                    if same_fact_identity(failure, &draft.fact) {
                        continue;
                    }
                    match fact_time(failure) {
                        None => ordering_unknown = true,
                        Some(failure_at) if failure_at == check_at => ordering_unknown = true,
                        Some(failure_at) if failure_at > check_at => {
                            push_failure(&mut failures_after, failure);
                        }
                        _ => {}
                    }
                }
            }
        },
    }

    let chronology = match draft.result {
        CheckResult::Failed => DecisionCheckChronology::Failed,
        CheckResult::Unknown => DecisionCheckChronology::UnknownOrdering,
        CheckResult::Passed => {
            let max_change = changes_after.iter().filter_map(fact_time).max();
            let max_failure = failures_after.iter().filter_map(fact_time).max();
            if !changes_after.is_empty() || !failures_after.is_empty() || legacy_stale {
                match (max_change, max_failure) {
                    (Some(change_at), Some(failure_at)) if failure_at > change_at => {
                        DecisionCheckChronology::LaterFailure
                    }
                    (Some(change_at), Some(failure_at)) if change_at > failure_at => {
                        DecisionCheckChronology::LaterReportedEdit
                    }
                    (Some(_), Some(_)) => DecisionCheckChronology::UnknownOrdering,
                    (None, Some(_)) => DecisionCheckChronology::LaterFailure,
                    (Some(_), None) => DecisionCheckChronology::LaterReportedEdit,
                    (None, None) if legacy_stale => DecisionCheckChronology::LaterReportedEdit,
                    (None, None) => DecisionCheckChronology::UnknownOrdering,
                }
            } else if ordering_unknown {
                DecisionCheckChronology::UnknownOrdering
            } else {
                DecisionCheckChronology::PassAfterChange
            }
        }
    };

    let stale = chronology == DecisionCheckChronology::LaterReportedEdit;

    DecisionCheck {
        key: draft.key.clone(),
        result: draft.result,
        fact: draft.fact.clone(),
        binding,
        chronology,
        stale,
        ordering_unknown,
        changes_after,
        failures_after,
        linked_artifact,
        matches_reviewed_revision,
    }
}

fn timing_only_possible(
    fact: &FactRef,
    exact_selected_artifact: Option<&ArtifactRevision>,
) -> bool {
    let Some(selected) = exact_selected_artifact else {
        return false;
    };
    fact_time(fact).is_some() && fact_time(&selected.fact).is_some()
}

fn latest_checks_per_category(
    checks: &[DecisionCheck],
    ambiguous_latest: &mut bool,
) -> Vec<DecisionCheck> {
    let mut grouped: BTreeMap<String, Vec<&DecisionCheck>> = BTreeMap::new();
    for check in checks {
        grouped
            .entry(check.key.check.clone())
            .or_default()
            .push(check);
    }
    let mut latest = Vec::new();
    for group in grouped.into_values() {
        if group.len() == 1 {
            latest.push(group[0].clone());
            continue;
        }
        if group.iter().any(|check| fact_time(&check.fact).is_none()) {
            *ambiguous_latest = true;
        }
        let max_time = group
            .iter()
            .filter_map(|check| fact_time(&check.fact))
            .max();
        if let Some(max_time) = max_time {
            let count = group
                .iter()
                .filter(|check| fact_time(&check.fact) == Some(max_time))
                .count();
            if count > 1 {
                *ambiguous_latest = true;
            }
        }
        let chosen = group
            .iter()
            .max_by(|left, right| fact_order(&left.fact).cmp(&fact_order(&right.fact)))
            .copied()
            .expect("group is non-empty");
        latest.push(chosen.clone());
    }
    latest
}

fn decision_verification_state(
    all_checks: &[DecisionCheck],
    latest_checks: &[DecisionCheck],
    ambiguous_latest: bool,
    capture_unsupported: bool,
    truncated_for_checks: bool,
) -> DecisionVerificationState {
    if all_checks.is_empty() {
        if capture_unsupported {
            return DecisionVerificationState::ChecksUnsupported;
        }
        if truncated_for_checks {
            return DecisionVerificationState::TruncatedCapture;
        }
        return DecisionVerificationState::NoChecks;
    }

    let latest_failed: Vec<&DecisionCheck> = latest_checks
        .iter()
        .filter(|check| check.result == CheckResult::Failed)
        .collect();
    let has_later_failure = latest_checks
        .iter()
        .any(|check| check.chronology == DecisionCheckChronology::LaterFailure);

    if !latest_failed.is_empty() || has_later_failure {
        let last_pass_time = all_checks
            .iter()
            .filter(|check| check.result == CheckResult::Passed)
            .filter_map(|check| fact_time(&check.fact))
            .max();
        let failed_after_pass = last_pass_time.is_some_and(|pass_at| {
            latest_failed
                .iter()
                .any(|failed| fact_time(&failed.fact).is_some_and(|failed_at| failed_at > pass_at))
        });
        if has_later_failure || failed_after_pass {
            return DecisionVerificationState::LaterFailure;
        }
        return DecisionVerificationState::FailedCheck;
    }

    let has_edit = latest_checks
        .iter()
        .any(|check| check.chronology == DecisionCheckChronology::LaterReportedEdit);
    if has_edit {
        return DecisionVerificationState::LaterReportedEdit;
    }

    if capture_unsupported {
        return DecisionVerificationState::ChecksUnsupported;
    }

    if truncated_for_checks {
        return DecisionVerificationState::TruncatedCapture;
    }

    if ambiguous_latest
        || latest_checks.iter().any(|check| {
            check.result == CheckResult::Unknown
                || check.chronology == DecisionCheckChronology::UnknownOrdering
        })
    {
        return DecisionVerificationState::UnknownOrdering;
    }
    DecisionVerificationState::PassAfterChange
}

fn aggregate_capture(
    captures: &[&CaptureCoverage],
    scope: &OutcomeScopeKey,
) -> (Option<CaptureState>, bool, bool) {
    if captures.is_empty() {
        return (None, false, false);
    }
    let mut effective: Option<CaptureState> = None;
    for capture in captures {
        if capture.scope.outcome_scope().as_ref() != Some(scope) {
            continue;
        }
        let class_state = capture.class(CaptureClass::Checks).map(|class| class.state);
        let state = match class_state {
            Some(CaptureState::Unsupported) => CaptureState::Unsupported,
            Some(state) => {
                if state == CaptureState::Captured
                    && (capture.evidence.state != CoverageState::Complete
                        || capture.evidence.page_truncated
                        || capture.evidence.collection_truncated
                        || capture.classes_truncated)
                {
                    CaptureState::Partial
                } else {
                    state
                }
            }
            None => match capture.state {
                CaptureState::Unsupported => CaptureState::Unsupported,
                CaptureState::Captured
                    if capture.evidence.state == CoverageState::Complete
                        && !capture.evidence.page_truncated
                        && !capture.evidence.collection_truncated
                        && !capture.classes_truncated =>
                {
                    CaptureState::Captured
                }
                CaptureState::Captured => CaptureState::Partial,
                other => other,
            },
        };
        effective = Some(match effective {
            None => state,
            Some(current) => combine_capture(current, state),
        });
    }
    match effective {
        None => (None, false, false),
        Some(state) => (
            Some(state),
            state == CaptureState::Unsupported,
            !state.is_complete() && !state.is_unsupported(),
        ),
    }
}

fn combine_capture(left: CaptureState, right: CaptureState) -> CaptureState {
    if left == CaptureState::Unsupported || right == CaptureState::Unsupported {
        CaptureState::Unsupported
    } else if left == CaptureState::Captured && right == CaptureState::Captured {
        CaptureState::Captured
    } else if left == CaptureState::Partial || right == CaptureState::Partial {
        CaptureState::Partial
    } else if left == CaptureState::Unavailable || right == CaptureState::Unavailable {
        CaptureState::Unavailable
    } else if left == CaptureState::MetadataOnly || right == CaptureState::MetadataOnly {
        CaptureState::MetadataOnly
    } else {
        CaptureState::Unknown
    }
}

fn collect_evidence_refs(
    scope: &OutcomeScopeKey,
    lifecycle: &SummaryValue<OutcomeSummary>,
    verification: &DecisionVerification,
    changes: &[FactRef],
    failures: &[FactRef],
    truncated: &mut bool,
    ignored_invalid_facts: &mut usize,
) -> Vec<EvidenceReference> {
    let mut refs: Vec<EvidenceReference> = Vec::new();
    let mut push = |kind: EvidenceReferenceKind,
                    fact: &FactRef,
                    role: EvidenceReferenceRole,
                    truncated: &mut bool| {
        if fact_scope(fact) != Some(scope.clone()) {
            *ignored_invalid_facts += 1;
            return;
        }
        if refs.iter().any(|existing| {
            existing.kind == kind && existing.fact == *fact && existing.role == role
        }) {
            return;
        }
        if refs.len() >= MAX_DECISION_EVIDENCE_REFS {
            *truncated = true;
            return;
        }
        refs.push(EvidenceReference {
            kind,
            fact: fact.clone(),
            role,
        });
    };
    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = lifecycle {
        push(
            EvidenceReferenceKind::Outcome,
            &outcome.fact,
            EvidenceReferenceRole::Primary,
            truncated,
        );
    }
    if let Some(selected) = &verification.selected_artifact {
        push(
            EvidenceReferenceKind::ArtifactRevision,
            &selected.fact,
            EvidenceReferenceRole::Supporting,
            truncated,
        );
    }
    for check in &verification.checks {
        push(
            EvidenceReferenceKind::Check,
            &check.fact,
            EvidenceReferenceRole::Primary,
            truncated,
        );
        if let Some(linked) = &check.linked_artifact {
            push(
                EvidenceReferenceKind::ArtifactRevision,
                &linked.fact,
                EvidenceReferenceRole::Supporting,
                truncated,
            );
        }
        for change in &check.changes_after {
            push(
                EvidenceReferenceKind::Change,
                change,
                EvidenceReferenceRole::Contradicting,
                truncated,
            );
        }
        for failure in &check.failures_after {
            push(
                EvidenceReferenceKind::Failure,
                failure,
                EvidenceReferenceRole::Contradicting,
                truncated,
            );
        }
    }
    let contradicting_change = |fact: &FactRef| {
        verification.checks.iter().any(|check| {
            check
                .changes_after
                .iter()
                .any(|later| same_fact_identity(later, fact))
        })
    };
    for change in changes {
        push(
            EvidenceReferenceKind::Change,
            change,
            if contradicting_change(change) {
                EvidenceReferenceRole::Contradicting
            } else {
                EvidenceReferenceRole::Supporting
            },
            truncated,
        );
    }
    for failure in failures {
        push(
            EvidenceReferenceKind::Failure,
            failure,
            EvidenceReferenceRole::Supporting,
            truncated,
        );
    }
    refs
}

fn observed_range(
    verification: Option<&ScopedRevisionVerification>,
    lifecycle: &SummaryValue<OutcomeSummary>,
    checks: &[DecisionCheck],
    changes: &[FactRef],
    failures: &[FactRef],
) -> (u64, u64) {
    let mut first: Option<u64> = None;
    let mut last: Option<u64> = None;
    let mut consider = |time: Option<u64>| {
        if let Some(time) = time {
            first = Some(first.map_or(time, |current| current.min(time)));
            last = Some(last.map_or(time, |current| current.max(time)));
        }
    };
    if let Some(verification) = verification {
        if verification.first_observed_at_unix_ns != 0 {
            consider(Some(verification.first_observed_at_unix_ns));
        }
        if verification.last_observed_at_unix_ns != 0 {
            consider(Some(verification.last_observed_at_unix_ns));
        }
    }
    if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = lifecycle {
        consider(fact_time(&outcome.fact));
    }
    for check in checks {
        consider(fact_time(&check.fact));
    }
    for change in changes {
        consider(fact_time(change));
    }
    for failure in failures {
        consider(fact_time(failure));
    }
    (first.unwrap_or(0), last.unwrap_or(0))
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

fn fact_time(fact: &FactRef) -> Option<u64> {
    fact.observed_at_unix_ns.filter(|time| *time != 0)
}

fn same_fact_identity(left: &FactRef, right: &FactRef) -> bool {
    left.source_id == right.source_id
        && clean_optional(left.session_id.as_deref()) == clean_optional(right.session_id.as_deref())
        && clean_optional(left.worker_id.as_deref()) == clean_optional(right.worker_id.as_deref())
        && clean_optional(left.turn_id.as_deref()) == clean_optional(right.turn_id.as_deref())
        && clean_optional(left.operation_id.as_deref())
            == clean_optional(right.operation_id.as_deref())
        && left.event_id == right.event_id
        && left.revision == right.revision
}

fn fact_order(fact: &FactRef) -> (bool, u64, &str, u32) {
    let time = fact_time(fact);
    (
        time.is_some(),
        time.unwrap_or(0),
        fact.event_id.as_str(),
        fact.revision,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_contracts::{
        ArtifactKind, ArtifactRevisionOrigin, ArtifactRevisionToken, CaptureClassCoverage,
        CaptureScope,
    };
    use crate::revision_verification::{
        CheckRevisionVerdict, RevisionCheckAssessment, RevisionEvidenceGap, RevisionVerdict,
        RevisionVerificationCoverage, ScopedRevisionVerification,
    };
    use crate::work_summary::{
        ActionResult, ActionSummary, ChangeEvidence, CheckFact,
        EvidenceCoverage as SummaryEvidenceCoverage, FactRef, OutcomeSummary, ReportedChangeFact,
        ReportedChangesSummary, SourceSessionKey, SourceSessionSummary, TurnWorkerKey,
        VerificationStatus, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION, WorkActionKind,
        WorkSummaryScope,
    };
    use crate::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationScope,
        ReadSnapshot,
    };

    const SOURCE: &str = "harness.synthetic-decision-a";
    const SESSION: &str = "decision-session";
    const TURN: &str = "decision-turn";
    const WORKER: &str = "decision-worker";
    const OTHER_WORKER: &str = "decision-other-worker";
    const SNAPSHOT: u64 = 7;

    fn source(value: &str) -> ExtensionId {
        ExtensionId::parse(value).expect("synthetic source id")
    }

    #[allow(clippy::too_many_arguments)]
    fn fact(
        source_id: &str,
        session_id: Option<&str>,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        operation_id: Option<&str>,
        event_id: &str,
        revision: u32,
        at: u64,
    ) -> FactRef {
        FactRef {
            source_id: source(source_id),
            session_id: session_id.map(str::to_owned),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: operation_id.map(str::to_owned),
            event_id: event_id.to_owned(),
            revision,
            observed_at_unix_ns: (at != 0).then_some(at),
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
        }
    }

    fn scoped_fact(event_id: &str, at: u64) -> FactRef {
        fact(
            SOURCE,
            Some(SESSION),
            Some(WORKER),
            Some(TURN),
            Some(&format!("op-{event_id}")),
            event_id,
            0,
            at,
        )
    }

    fn scope(
        source_id: &str,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: source(source_id),
            session_id: session_id.to_owned(),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
        }
    }

    fn default_scope() -> OutcomeScopeKey {
        scope(SOURCE, SESSION, Some(WORKER), Some(TURN))
    }

    fn complete_evidence_coverage() -> SummaryEvidenceCoverage {
        SummaryEvidenceCoverage {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            retained_observations: Some(4),
            receipt_sequence: Some(4),
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            reasons: Vec::new(),
        }
    }

    fn new_summary(scope: &OutcomeScopeKey) -> WorkSummary {
        let turn_worker =
            (scope.worker_id.is_some() || scope.turn_id.is_some()).then(|| TurnWorkerKey {
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
            });
        WorkSummary {
            contract_version: WORK_SUMMARY_CONTRACT_VERSION,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: scope.source_id.clone(),
                    session_id: scope.session_id.clone(),
                },
                turn_worker,
                snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            },
            task: SummaryValue::Unknown,
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Absent,
                updated_at_unix_ns: None,
            },
            turn_worker: SummaryValue::Unknown,
            latest_action: SummaryValue::Unknown,
            pending_request: SummaryValue::Unknown,
            reported_changes: SummaryValue::Unknown,
            verification: SummaryValue::Unknown,
            outcome: SummaryValue::Unknown,
            usage: SummaryValue::Unknown,
            evidence_refs: Vec::new(),
            evidence_coverage: complete_evidence_coverage(),
        }
    }

    fn set_outcome(summary: &mut WorkSummary, state: OutcomeState, fact: FactRef) {
        summary.outcome = SummaryValue::Known(OutcomeSummary {
            state,
            reason_code: None,
            fact,
        });
    }

    fn set_checks(summary: &mut WorkSummary, checks: Vec<CheckFact>, truncated: bool) {
        summary.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Unknown,
            checks_total: SummaryValue::Known(checks.len() as u64),
            failed_checks: SummaryValue::Known(0),
            checks,
            checks_truncated: truncated,
        });
    }

    fn check_fact(category: &str, result: CheckResult, fact: FactRef) -> CheckFact {
        CheckFact {
            category: category.to_owned(),
            result,
            fact,
        }
    }

    fn set_changes(summary: &mut WorkSummary, records: Vec<ReportedChangeFact>, truncated: bool) {
        summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
            records_total: SummaryValue::Known(records.len() as u64),
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            reported_targets: SummaryValue::Unknown,
            records,
            records_truncated: truncated,
        });
    }

    fn change_fact(evidence: ChangeEvidence, fact: FactRef) -> ReportedChangeFact {
        ReportedChangeFact {
            evidence,
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            files: SummaryValue::Unknown,
            fact,
        }
    }

    fn token(index: usize) -> ArtifactRevisionToken {
        ArtifactRevisionToken::parse(format!("sha256:{:064x}", index)).unwrap()
    }

    fn artifact(event_id: &str, at: u64, revision_index: usize) -> ArtifactRevision {
        ArtifactRevision {
            artifact_kind: ArtifactKind::parse("workspace").unwrap(),
            revision: SummaryValue::Known(token(revision_index)),
            origin: ArtifactRevisionOrigin::ProducerDeclared,
            fact: scoped_fact(event_id, at),
        }
    }

    fn complete_revision_coverage() -> RevisionVerificationCoverage {
        RevisionVerificationCoverage {
            outcome_coverage: CoverageState::Complete,
            page_truncated: false,
            outcome_truncated: false,
            artifacts_truncated: false,
            links_truncated: false,
            contradictions_truncated: false,
            contradiction_facts_truncated: false,
            evidence_refs_truncated: false,
            reasons: Vec::<RevisionEvidenceGap>::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn revision_scope(
        scope: OutcomeScopeKey,
        selected: Option<ArtifactRevision>,
        exact_selected: Option<ArtifactRevision>,
        checks: Vec<RevisionCheckAssessment>,
        outcome: Option<crate::turn_lifecycle::TurnOutcome>,
    ) -> ScopedRevisionVerification {
        ScopedRevisionVerification {
            scope,
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            outcome,
            verification_status: VerificationStatus::Unknown,
            verdict: RevisionVerdict::RevisionOrCoverageUnknown,
            selected_artifact: selected,
            exact_selected_artifact: exact_selected,
            checks,
            contradictions: Vec::new(),
            evidence_refs: Vec::new(),
            coverage: complete_revision_coverage(),
            first_observed_at_unix_ns: 0,
            last_observed_at_unix_ns: 0,
        }
    }

    #[allow(clippy::too_many_arguments)] // Focused table-test fixture builder.
    fn assessment(
        scope: &OutcomeScopeKey,
        check: FactRef,
        result: CheckResult,
        link_state: RevisionLinkState,
        linked_artifact: Option<ArtifactRevision>,
        matches_selected: bool,
        stale: bool,
        ordering_unknown: bool,
        changes_after: Vec<FactRef>,
    ) -> RevisionCheckAssessment {
        let category = "test";
        RevisionCheckAssessment {
            key: CheckScopeKey {
                scope: scope.clone(),
                check: category.to_owned(),
            },
            result,
            fact: check,
            stale,
            ordering_unknown,
            changes_after,
            link_state,
            linked_artifact,
            matches_selected_artifact: matches_selected,
            verdict: CheckRevisionVerdict::RevisionUnknown,
        }
    }

    fn revision_reduction(scope: ScopedRevisionVerification) -> RevisionVerificationReduction {
        RevisionVerificationReduction {
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            page_truncated: false,
            scopes: vec![scope],
            unresolved_links: 0,
            unattached_artifact_revisions: 0,
            unattached_links: 0,
        }
    }

    fn empty_revision() -> RevisionVerificationReduction {
        RevisionVerificationReduction {
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            page_truncated: false,
            scopes: Vec::new(),
            unresolved_links: 0,
            unattached_artifact_revisions: 0,
            unattached_links: 0,
        }
    }

    fn capture_for(scope: &OutcomeScopeKey, state: CaptureState) -> CaptureCoverage {
        let checks_state = state;
        CaptureCoverage {
            scope: CaptureScope {
                source_id: scope.source_id.clone(),
                session_id: Some(scope.session_id.clone()),
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
                snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            },
            state: if state == CaptureState::Unsupported {
                CaptureState::Captured
            } else {
                state
            },
            evidence: SummaryEvidenceCoverage {
                state: if state == CaptureState::Captured {
                    CoverageState::Complete
                } else {
                    CoverageState::Partial
                },
                page_truncated: false,
                collection_truncated: false,
                retained_observations: Some(1),
                receipt_sequence: Some(1),
                snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
                reasons: Vec::new(),
            },
            classes: vec![CaptureClassCoverage {
                class: CaptureClass::Checks,
                state: checks_state,
                observed: if state == CaptureState::Captured {
                    SummaryValue::Known(1)
                } else {
                    SummaryValue::Unknown
                },
                expected: SummaryValue::Unknown,
                reasons: Vec::new(),
            }],
            classes_truncated: false,
            reasons: Vec::new(),
        }
    }

    fn project(
        verification: &RevisionVerificationReduction,
        summaries: &[WorkSummary],
        capture: &[CaptureCoverage],
    ) -> DecisionVerdictReduction {
        project_decision_verdicts(verification, summaries, capture, false)
    }

    fn decision<'a>(
        reduction: &'a DecisionVerdictReduction,
        scope: &OutcomeScopeKey,
    ) -> &'a DecisionVerdict {
        reduction.scope(scope).expect("scope present")
    }

    #[test]
    fn decision_table_separates_lifecycle_and_check_states() {
        // (name, checks [category, result, time], changes [time], lifecycle,
        //  expected verification state)
        #[allow(clippy::type_complexity)]
        let cases: Vec<(
            &str,
            Vec<(&str, CheckResult, u64)>,
            Vec<u64>,
            OutcomeState,
            DecisionVerificationState,
        )> = vec![
            (
                "pass after change",
                vec![("test", CheckResult::Passed, 200)],
                vec![100],
                OutcomeState::Completed,
                DecisionVerificationState::PassAfterChange,
            ),
            (
                "later reported edit",
                vec![("test", CheckResult::Passed, 200)],
                vec![300],
                OutcomeState::Completed,
                DecisionVerificationState::LaterReportedEdit,
            ),
            (
                "later failure",
                vec![
                    ("test", CheckResult::Passed, 200),
                    ("lint", CheckResult::Failed, 300),
                ],
                vec![],
                OutcomeState::Running,
                DecisionVerificationState::LaterFailure,
            ),
            (
                "tie between pass and edit",
                vec![("test", CheckResult::Passed, 200)],
                vec![200],
                OutcomeState::Completed,
                DecisionVerificationState::UnknownOrdering,
            ),
            (
                "missing check timestamp",
                vec![("test", CheckResult::Passed, 0)],
                vec![100],
                OutcomeState::Completed,
                DecisionVerificationState::UnknownOrdering,
            ),
            (
                "no checks",
                vec![],
                vec![],
                OutcomeState::Completed,
                DecisionVerificationState::NoChecks,
            ),
            (
                "edits after passing retry",
                vec![
                    ("test", CheckResult::Passed, 100),
                    ("test", CheckResult::Failed, 150),
                    ("test", CheckResult::Passed, 200),
                ],
                vec![300],
                OutcomeState::Completed,
                DecisionVerificationState::LaterReportedEdit,
            ),
            (
                "passing retry after edit",
                vec![
                    ("test", CheckResult::Passed, 100),
                    ("test", CheckResult::Failed, 250),
                    ("test", CheckResult::Passed, 300),
                ],
                vec![200],
                OutcomeState::Completed,
                DecisionVerificationState::PassAfterChange,
            ),
            (
                "failed check only",
                vec![("test", CheckResult::Failed, 200)],
                vec![],
                OutcomeState::Completed,
                DecisionVerificationState::FailedCheck,
            ),
        ];

        for (name, checks, changes, lifecycle_state, expected) in cases {
            let mut summary = new_summary(&default_scope());
            set_outcome(&mut summary, lifecycle_state, scoped_fact("outcome", 10));
            let check_facts = checks
                .iter()
                .enumerate()
                .map(|(index, (category, result, at))| {
                    check_fact(
                        category,
                        *result,
                        scoped_fact(&format!("check-{index}"), *at),
                    )
                })
                .collect();
            set_checks(&mut summary, check_facts, false);
            let change_facts = changes
                .iter()
                .enumerate()
                .map(|(index, at)| {
                    change_fact(
                        ChangeEvidence::ReportedEdit,
                        scoped_fact(&format!("edit-{index}"), *at),
                    )
                })
                .collect();
            set_changes(&mut summary, change_facts, false);

            let reduction = project(&empty_revision(), &[summary], &[]);
            let verdict = decision(&reduction, &default_scope());
            assert_eq!(verdict.verification.state, expected, "case {name}: state");
            assert_eq!(
                verdict.lifecycle.known().map(|outcome| outcome.state),
                Some(lifecycle_state),
                "case {name}: lifecycle stays independent"
            );
            if name == "later reported edit" {
                let check = &verdict.verification.latest_checks[0];
                assert_eq!(check.chronology, DecisionCheckChronology::LaterReportedEdit);
                assert!(check.stale);
                assert_eq!(check.changes_after.len(), 1);
            }
            if name == "tie between pass and edit" {
                let check = &verdict.verification.latest_checks[0];
                assert_eq!(check.chronology, DecisionCheckChronology::UnknownOrdering);
                assert!(check.ordering_unknown);
                assert!(!check.stale);
            }
            if name == "later failure" {
                let passed = verdict
                    .verification
                    .checks
                    .iter()
                    .find(|check| check.key.check == "test")
                    .unwrap();
                assert_eq!(passed.chronology, DecisionCheckChronology::LaterFailure);
                assert_eq!(passed.failures_after.len(), 1);
            }
            if name == "failed check only" {
                let check = &verdict.verification.latest_checks[0];
                assert_eq!(check.chronology, DecisionCheckChronology::Failed);
            }
            if name == "no checks" {
                assert!(verdict.verification.checks.is_empty());
            }
        }
    }

    #[test]
    fn truncated_capture_and_unsupported_checks_stay_distinct_from_no_checks() {
        // Complete capture, no checks.
        let clean = project(&empty_revision(), &[new_summary(&default_scope())], &[]);
        assert_eq!(
            decision(&clean, &default_scope()).verification.state,
            DecisionVerificationState::NoChecks
        );

        // Checks capture is explicitly unsupported.
        let unsupported_capture = capture_for(&default_scope(), CaptureState::Unsupported);
        let unsupported = project(
            &empty_revision(),
            &[new_summary(&default_scope())],
            &[unsupported_capture],
        );
        let verdict = decision(&unsupported, &default_scope());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::ChecksUnsupported
        );
        assert_eq!(
            verdict.coverage.checks_capture,
            Some(CaptureState::Unsupported)
        );

        // Checks capture is partial.
        let partial_capture = capture_for(&default_scope(), CaptureState::Partial);
        let partial = project(
            &empty_revision(),
            &[new_summary(&default_scope())],
            &[partial_capture],
        );
        let verdict = decision(&partial, &default_scope());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::TruncatedCapture
        );
        assert!(verdict.coverage.is_partial());

        // Summary explicitly reports truncated checks.
        let mut truncated_summary = new_summary(&default_scope());
        set_checks(
            &mut truncated_summary,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                scoped_fact("check-pass", 100),
            )],
            true,
        );
        let truncated = project(&empty_revision(), &[truncated_summary], &[]);
        let verdict = decision(&truncated, &default_scope());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::TruncatedCapture
        );
        assert!(verdict.coverage.checks_truncated);
    }

    #[test]
    fn artifact_binding_is_separate_from_chronology() {
        let scope = default_scope();
        let selected = artifact("artifact-selected", 500, 2);
        let old = artifact("artifact-old", 450, 1);
        let check = scoped_fact("check-pass", 200);
        let edit = scoped_fact("edit-later", 600);

        // Table: (name, link_state, linked, matches, expected binding, expected run-against)
        let cases = vec![
            (
                "source linked",
                RevisionLinkState::Exact,
                Some(selected.clone()),
                true,
                DecisionArtifactBinding::SourceLinked,
                true,
            ),
            (
                "other revision",
                RevisionLinkState::Exact,
                Some(old.clone()),
                false,
                DecisionArtifactBinding::OtherRevision,
                false,
            ),
            (
                "conflicting links",
                RevisionLinkState::Conflicting,
                None,
                false,
                DecisionArtifactBinding::Conflicting,
                false,
            ),
            (
                "non-exact link",
                RevisionLinkState::NonExact,
                None,
                false,
                DecisionArtifactBinding::Conflicting,
                false,
            ),
            (
                "timing only",
                RevisionLinkState::Missing,
                None,
                false,
                DecisionArtifactBinding::TimingOnly,
                false,
            ),
            (
                "absent without reviewed revision",
                RevisionLinkState::Missing,
                None,
                false,
                DecisionArtifactBinding::Absent,
                false,
            ),
        ];

        for (name, link_state, linked, matches, expected_binding, expected_run) in cases {
            let check_fact_ref = if name == "timing only" {
                scoped_fact("check-pass", 200)
            } else if name == "absent without reviewed revision" {
                scoped_fact("check-pass", 0)
            } else {
                check.clone()
            };
            let mut summary = new_summary(&scope);
            set_checks(
                &mut summary,
                vec![check_fact(
                    "test",
                    CheckResult::Passed,
                    check_fact_ref.clone(),
                )],
                false,
            );
            if name == "timing only" {
                set_changes(
                    &mut summary,
                    vec![change_fact(ChangeEvidence::ReportedEdit, edit.clone())],
                    false,
                );
            }
            let verification = revision_scope(
                scope.clone(),
                Some(selected.clone()),
                Some(selected.clone()),
                vec![assessment(
                    &scope,
                    check_fact_ref.clone(),
                    CheckResult::Passed,
                    link_state,
                    linked,
                    matches,
                    false,
                    false,
                    Vec::new(),
                )],
                None,
            );
            let reduction = project(&revision_reduction(verification), &[summary], &[]);
            let decision = decision(&reduction, &scope);
            let decision_check = &decision.verification.latest_checks[0];
            assert_eq!(
                decision_check.binding, expected_binding,
                "case {name}: binding"
            );
            assert_eq!(
                decision_check.is_run_against_reviewed_revision(),
                expected_run,
                "case {name}: run against reviewed revision"
            );
            if name == "timing only" {
                // No later edit compared with the check at t=200? Edit is at 600,
                // so this check is chronologically stale despite timing-only binding.
                assert_eq!(
                    decision_check.chronology,
                    DecisionCheckChronology::LaterReportedEdit
                );
                assert!(!decision_check.is_run_against_reviewed_revision());
            }
        }

        // Exact artifact association and chronological ordering are independent.
        let mut summary = new_summary(&scope);
        set_checks(
            &mut summary,
            vec![check_fact("test", CheckResult::Passed, check.clone())],
            false,
        );
        set_changes(
            &mut summary,
            vec![change_fact(ChangeEvidence::ReportedEdit, edit.clone())],
            false,
        );
        let verification = revision_scope(
            scope.clone(),
            Some(selected.clone()),
            Some(selected.clone()),
            vec![assessment(
                &scope,
                check.clone(),
                CheckResult::Passed,
                RevisionLinkState::Exact,
                Some(selected.clone()),
                true,
                false,
                false,
                Vec::new(),
            )],
            None,
        );
        let reduction = project(&revision_reduction(verification), &[summary], &[]);
        let decision_check = &decision(&reduction, &scope).verification.latest_checks[0];
        assert_eq!(
            decision_check.binding,
            DecisionArtifactBinding::SourceLinked
        );
        assert!(decision_check.is_run_against_reviewed_revision());
        assert_eq!(
            decision_check.chronology,
            DecisionCheckChronology::LaterReportedEdit
        );
        assert!(decision_check.stale);
    }

    #[test]
    fn unrelated_commands_and_source_only_claims_do_not_change_verdict() {
        // Observation-level path with a failed unrelated shell command and
        // source-only lifecycle/check/artifact claims.
        let session_check = Observation {
            harness_id: source(SOURCE),
            event_id: "session-check".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: Some(WORKER.into()),
                turn_id: Some(TURN.into()),
                operation_id: Some("op-session-check".into()),
            },
            observed_at_unix_ns: 200,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "passed".into(),
            },
        };
        let session_lifecycle = Observation {
            harness_id: source(SOURCE),
            event_id: "session-complete".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: Some(WORKER.into()),
                turn_id: Some(TURN.into()),
                operation_id: None,
            },
            observed_at_unix_ns: 300,
            kind: ObservationKind::Lifecycle {
                state: "completed".into(),
                reason_code: None,
            },
        };
        let unrelated_command = Observation {
            harness_id: source(SOURCE),
            event_id: "shell-failed".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: Some(WORKER.into()),
                turn_id: Some(TURN.into()),
                operation_id: Some("op-shell".into()),
            },
            observed_at_unix_ns: 400,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
                operation: None,
            },
        };
        let source_only_lifecycle = Observation {
            harness_id: source(SOURCE),
            event_id: "source-claim".into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 500,
            kind: ObservationKind::Lifecycle {
                state: "failed".into(),
                reason_code: None,
            },
        };
        let source_only_check = Observation {
            harness_id: source(SOURCE),
            event_id: "source-check".into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 600,
            kind: ObservationKind::Check {
                category: "test".into(),
                result: "failed".into(),
            },
        };
        let evidence = vec![
            session_check,
            session_lifecycle,
            unrelated_command,
            source_only_lifecycle,
            source_only_check,
        ];
        let reduction = reduce_decision_verdicts(
            &evidence,
            &[],
            &[],
            Some(ReadSnapshot::from(SNAPSHOT)),
            false,
        );
        assert_eq!(reduction.verdicts.len(), 1);
        let verdict = decision(&reduction, &default_scope());
        assert_eq!(
            verdict.lifecycle.known().map(|outcome| outcome.state),
            Some(OutcomeState::Completed)
        );
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::PassAfterChange
        );
        assert_eq!(verdict.verification.latest_checks.len(), 1);
        assert_eq!(
            verdict.verification.latest_checks[0].result,
            CheckResult::Passed
        );

        // A source-only capture scope is ignored and never attaches to a session.
        let mut source_capture = capture_for(&default_scope(), CaptureState::Unsupported);
        source_capture.scope.session_id = None;
        source_capture.scope.worker_id = None;
        source_capture.scope.turn_id = None;
        let reduction = project(
            &empty_revision(),
            &[new_summary(&default_scope())],
            &[source_capture],
        );
        assert_eq!(reduction.ignored_capture_scopes, 1);
        assert_eq!(
            decision(&reduction, &default_scope()).verification.state,
            DecisionVerificationState::NoChecks
        );

        // A summary check whose fact claims a source-only scope is rejected.
        let mut invalid = new_summary(&default_scope());
        set_checks(
            &mut invalid,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                fact(SOURCE, None, None, None, None, "source-check", 0, 100),
            )],
            false,
        );
        let reduction = project(&empty_revision(), &[invalid], &[]);
        assert_eq!(reduction.ignored_invalid_facts, 1);
        assert_eq!(
            decision(&reduction, &default_scope()).verification.state,
            DecisionVerificationState::NoChecks
        );
    }

    #[test]
    fn worker_isolation_and_exact_owner_scoping() {
        let worker_a = default_scope();
        let worker_b = scope(SOURCE, SESSION, Some(OTHER_WORKER), Some(TURN));
        let main_session = scope(SOURCE, SESSION, None, None);

        let mut summary_a = new_summary(&worker_a);
        set_outcome(
            &mut summary_a,
            OutcomeState::Completed,
            fact(
                SOURCE,
                Some(SESSION),
                Some(WORKER),
                Some(TURN),
                None,
                "outcome-a",
                0,
                10,
            ),
        );
        set_checks(
            &mut summary_a,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                fact(
                    SOURCE,
                    Some(SESSION),
                    Some(WORKER),
                    Some(TURN),
                    Some("op-a"),
                    "check-a",
                    0,
                    100,
                ),
            )],
            false,
        );

        let mut summary_b = new_summary(&worker_b);
        set_outcome(
            &mut summary_b,
            OutcomeState::Failed,
            fact(
                SOURCE,
                Some(SESSION),
                Some(OTHER_WORKER),
                Some(TURN),
                None,
                "outcome-b",
                0,
                10,
            ),
        );
        set_checks(
            &mut summary_b,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                fact(
                    SOURCE,
                    Some(SESSION),
                    Some(OTHER_WORKER),
                    Some(TURN),
                    Some("op-b"),
                    "check-b",
                    0,
                    100,
                ),
            )],
            false,
        );
        // A sibling worker fact inside summary_b must not leak to worker_a.
        set_changes(
            &mut summary_b,
            vec![change_fact(
                ChangeEvidence::ReportedEdit,
                fact(
                    SOURCE,
                    Some(SESSION),
                    Some(WORKER),
                    Some(TURN),
                    Some("op-leak"),
                    "edit-a-leak",
                    0,
                    200,
                ),
            )],
            false,
        );

        let mut main = new_summary(&main_session);
        set_checks(
            &mut main,
            vec![check_fact(
                "test",
                CheckResult::Failed,
                fact(
                    SOURCE,
                    Some(SESSION),
                    None,
                    None,
                    Some("op-main"),
                    "check-main",
                    0,
                    100,
                ),
            )],
            false,
        );

        // Capture coverage for worker A unsupported must not affect worker B.
        let capture_a = capture_for(&worker_a, CaptureState::Unsupported);
        let reduction = project(
            &empty_revision(),
            &[summary_a, summary_b, main],
            &[capture_a],
        );

        let verdict_a = decision(&reduction, &worker_a);
        assert_eq!(
            verdict_a.verification.state,
            DecisionVerificationState::ChecksUnsupported
        );
        assert_eq!(
            verdict_a.verification.latest_checks[0].fact.event_id,
            "check-a"
        );
        assert_eq!(
            verdict_a.lifecycle.known().map(|outcome| outcome.state),
            Some(OutcomeState::Completed)
        );

        let verdict_b = decision(&reduction, &worker_b);
        // Summary B's injected worker-A edit fact is rejected, so its own pass
        // remains current.
        assert_eq!(
            verdict_b.verification.state,
            DecisionVerificationState::PassAfterChange
        );
        assert_eq!(
            verdict_b.lifecycle.known().map(|outcome| outcome.state),
            Some(OutcomeState::Failed)
        );
        assert_eq!(
            verdict_b.verification.latest_checks[0].fact.event_id,
            "check-b"
        );
        assert!(reduction.ignored_invalid_facts >= 1);

        let verdict_main = decision(&reduction, &main_session);
        assert_eq!(
            verdict_main.verification.state,
            DecisionVerificationState::FailedCheck
        );
        assert_eq!(verdict_main.verification.latest_checks.len(), 1);
        assert_eq!(
            verdict_main.verification.latest_checks[0].fact.event_id,
            "check-main"
        );
    }

    #[test]
    fn lifecycle_failure_and_check_state_remain_independent() {
        let scope = default_scope();
        let mut summary = new_summary(&scope);
        set_outcome(
            &mut summary,
            OutcomeState::Completed,
            scoped_fact("outcome", 10),
        );
        set_checks(
            &mut summary,
            vec![check_fact(
                "test",
                CheckResult::Failed,
                scoped_fact("check-failed", 100),
            )],
            false,
        );
        let reduction = project(&empty_revision(), &[summary], &[]);
        let verdict = decision(&reduction, &scope);
        assert_eq!(
            verdict.lifecycle.known().map(|outcome| outcome.state),
            Some(OutcomeState::Completed)
        );
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::FailedCheck
        );

        // Failed lifecycle does not make an independent passing check failed.
        let mut summary = new_summary(&scope);
        set_outcome(
            &mut summary,
            OutcomeState::Failed,
            scoped_fact("outcome-failed", 300),
        );
        set_checks(
            &mut summary,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                scoped_fact("check-pass", 100),
            )],
            false,
        );
        let reduction = project(&empty_revision(), &[summary], &[]);
        let verdict = decision(&reduction, &scope);
        assert_eq!(
            verdict.lifecycle.known().map(|outcome| outcome.state),
            Some(OutcomeState::Failed)
        );
        // A lifecycle failure after the passing check is reported as a later
        // failure, without rewriting the check result or lifecycle state.
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::LaterFailure
        );
        assert_eq!(
            verdict.verification.latest_checks[0].result,
            CheckResult::Passed
        );
        assert_eq!(
            verdict.verification.latest_checks[0].chronology,
            DecisionCheckChronology::LaterFailure
        );

        // Unknown lifecycle does not become a pass or a failure from checks.
        let mut summary = new_summary(&scope);
        set_checks(
            &mut summary,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                scoped_fact("check-pass", 100),
            )],
            false,
        );
        let reduction = project(&empty_revision(), &[summary], &[]);
        let verdict = decision(&reduction, &scope);
        assert_eq!(verdict.lifecycle, SummaryValue::Unknown);
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::PassAfterChange
        );
    }

    #[test]
    fn unrelated_action_failure_is_not_a_later_failure() {
        let mut summary = new_summary(&default_scope());
        set_outcome(
            &mut summary,
            OutcomeState::Completed,
            scoped_fact("outcome", 10),
        );
        summary.latest_action = SummaryValue::Known(ActionSummary {
            kind: WorkActionKind::Command,
            result: ActionResult::Failed,
            label: "Command".into(),
            fact: scoped_fact("shell-failed", 300),
        });
        set_checks(
            &mut summary,
            vec![check_fact(
                "test",
                CheckResult::Passed,
                scoped_fact("check-pass", 100),
            )],
            false,
        );
        // An attempted file operation is not a confirmed reported edit.
        set_changes(
            &mut summary,
            vec![change_fact(
                ChangeEvidence::AttemptedFileOperation,
                scoped_fact("file-tool", 200),
            )],
            false,
        );
        let reduction = project(&empty_revision(), &[summary], &[]);
        let verdict = decision(&reduction, &default_scope());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::PassAfterChange
        );
    }

    #[test]
    fn ties_between_retries_are_unknown_ordering() {
        let mut summary = new_summary(&default_scope());
        set_outcome(
            &mut summary,
            OutcomeState::Completed,
            scoped_fact("outcome", 10),
        );
        set_checks(
            &mut summary,
            vec![
                check_fact("test", CheckResult::Passed, scoped_fact("check-a", 100)),
                check_fact("test", CheckResult::Passed, scoped_fact("check-b", 100)),
            ],
            false,
        );
        let reduction = project(&empty_revision(), &[summary], &[]);
        let verdict = decision(&reduction, &default_scope());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::UnknownOrdering
        );
    }

    #[test]
    fn evidence_references_stay_scoped_and_bounded() {
        let scope = default_scope();
        let selected = artifact("artifact-selected", 50, 1);
        let check = scoped_fact("check-pass", 100);
        let mut summary = new_summary(&scope);
        set_outcome(
            &mut summary,
            OutcomeState::Completed,
            scoped_fact("outcome", 10),
        );
        set_checks(
            &mut summary,
            vec![check_fact("test", CheckResult::Passed, check.clone())],
            false,
        );
        let verification = revision_scope(
            scope.clone(),
            Some(selected.clone()),
            Some(selected.clone()),
            vec![assessment(
                &scope,
                check,
                CheckResult::Passed,
                RevisionLinkState::Exact,
                Some(selected),
                true,
                false,
                false,
                Vec::new(),
            )],
            None,
        );
        let reduction = project(&revision_reduction(verification), &[summary], &[]);
        let verdict = decision(&reduction, &scope);
        assert!(
            verdict
                .evidence_refs
                .iter()
                .all(|reference| { fact_scope(&reference.fact) == Some(scope.clone()) })
        );
        assert!(
            verdict
                .evidence_refs
                .iter()
                .any(|reference| { reference.kind == EvidenceReferenceKind::ArtifactRevision })
        );
        assert_eq!(
            verdict.verification.latest_checks[0].binding,
            DecisionArtifactBinding::SourceLinked
        );
        assert!(verdict.coverage.is_complete());
        assert_eq!(
            verdict.verification.state,
            DecisionVerificationState::PassAfterChange
        );
    }
}
