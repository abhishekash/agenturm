//! Pure provider-neutral revision-aware verification and contradiction reducer.
//!
//! This module extends [`crate::verification_outcome`] without changing its
//! chronological semantics. It consumes the exact artifact/revision link
//! projection from [`crate::artifact_revision`] and keeps these verdicts
//! distinct:
//! - `passed_for_recorded_revision`: an explicitly recorded passing check is
//!   linked to the same recorded artifact revision selected for the exact
//!   scope, with no later compatible change and complete input coverage;
//! - `passed_before_later_change`: chronological evidence only, a passing check
//!   predates a later compatible change;
//! - `failed_for_recorded_revision`: an explicitly recorded failing check is
//!   linked to the same recorded artifact revision selected for the exact
//!   scope;
//! - `no_applicable_check_recorded`: a complete view of the exact scope has no
//!   applicable check;
//! - `revision_or_coverage_unknown`: linkage, revision, ordering or coverage is
//!   missing, partial, withheld, conflicting or otherwise not exact.
//!
//! None of these labels attest to a current worktree, an independent check, or
//! a release. Sibling scopes, other operation identities and old revisions
//! never validate the selected artifact. Reviewer acknowledgement is a separate
//! lightweight marker and never changes evidence status.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::artifact_revision::{ArtifactRevisionProjection, project_artifact_revisions};
use crate::evidence_contracts::{
    ArtifactLinkEvidence, ArtifactRevision, EvidenceBasis, EvidenceReference,
    EvidenceReferenceKind, EvidenceReferenceRole, MAX_REVIEW_EVIDENCE_REFS,
};
use crate::turn_lifecycle::TurnOutcome;
use crate::verification_outcome::{
    CheckScopeKey, FailureKind, OutcomeScopeKey, ScopedVerificationOutcome,
    VerificationOutcomeReduction, reduce_verification_outcomes,
};
use crate::work_summary::{
    CheckResult, CoverageState, FactRef, OutcomeState, SummaryValue, VerificationStatus,
};
use crate::{
    ExtensionId, Observation, ObservationKind, ObservationScope, ReadSnapshot, RelationshipKind,
};

/// Maximum artifact revisions retained per exact scope.
pub const MAX_REVISION_ARTIFACTS_PER_SCOPE: usize = 32;
/// Maximum artifact links retained per exact scope.
pub const MAX_REVISION_LINKS_PER_SCOPE: usize = 64;
/// Maximum completion contradictions retained per exact scope.
pub const MAX_REVISION_CONTRADICTIONS: usize = 16;
/// Maximum fact references retained inside one contradiction.
pub const MAX_CONTRADICTION_FACTS: usize = 8;
/// Maximum evidence references retained per exact scope.
pub const MAX_REVISION_EVIDENCE_REFS: usize = MAX_REVIEW_EVIDENCE_REFS;
/// Maximum closed gap reasons retained per exact scope.
pub const MAX_REVISION_GAP_REASONS: usize = 16;

/// Closed revision-aware verdict for one exact scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RevisionVerdict {
    PassedForRecordedRevision,
    PassedBeforeLaterChange,
    FailedForRecordedRevision,
    NoApplicableCheckRecorded,
    RevisionOrCoverageUnknown,
}

impl RevisionVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PassedForRecordedRevision => "passed_for_recorded_revision",
            Self::PassedBeforeLaterChange => "passed_before_later_change",
            Self::FailedForRecordedRevision => "failed_for_recorded_revision",
            Self::NoApplicableCheckRecorded => "no_applicable_check_recorded",
            Self::RevisionOrCoverageUnknown => "revision_or_coverage_unknown",
        }
    }

    /// True only for an exact recorded-revision pass or failure. It never
    /// means a current worktree or independent verification claim.
    pub fn is_exact_recorded_revision(self) -> bool {
        matches!(
            self,
            Self::PassedForRecordedRevision | Self::FailedForRecordedRevision
        )
    }
}

/// Closed revision-aware verdict for one latest check category.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum CheckRevisionVerdict {
    PassedForRecordedRevision,
    FailedForRecordedRevision,
    PassedBeforeLaterChange,
    OtherRevision,
    RevisionUnknown,
}

/// How a check fact links to recorded artifact revisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RevisionLinkState {
    /// Exactly one distinct recorded artifact revision links this exact fact.
    Exact,
    /// At least one link references this fact but linkage or revision is not
    /// exact, withheld, unknown or non-recorded.
    NonExact,
    /// Multiple distinct recorded artifact revisions link this exact fact.
    Conflicting,
    /// No link references this exact fact identity.
    Missing,
}

/// One bounded per-check assessment preserving check category and exact
/// operation scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionCheckAssessment {
    pub key: CheckScopeKey,
    pub result: CheckResult,
    pub fact: FactRef,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub changes_after: Vec<FactRef>,
    pub link_state: RevisionLinkState,
    /// Present only when `link_state` is [`RevisionLinkState::Exact`].
    pub linked_artifact: Option<ArtifactRevision>,
    /// True only when an exact linked artifact names the same artifact kind
    /// and revision token as the latest recorded artifact selected for this
    /// exact scope.
    pub matches_selected_artifact: bool,
    pub verdict: CheckRevisionVerdict,
}

/// Closed completion contradiction kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum CompletionContradictionKind {
    FailedCheck,
    StaleCheck,
    FailedDelegatedWorker,
    NoApplicableCheck,
    IntermittentAttempts,
}

/// One retained-evidence contradiction to a claimed completion. Facts are
/// exact admitted metadata references, bounded per contradiction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionContradiction {
    pub kind: CompletionContradictionKind,
    pub check: Option<CheckScopeKey>,
    pub worker_scope: Option<OutcomeScopeKey>,
    pub facts: Vec<FactRef>,
    pub facts_truncated: bool,
}

/// Closed reasons why revision verification is not exact or is bounded.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RevisionEvidenceGap {
    NoRecordedCheck,
    NoRecordedArtifactRevision,
    SelectedArtifactRevisionNotExact,
    MissingExactLink,
    NonExactLink,
    ConflictingExactLinks,
    LinkedDifferentRevision,
    LaterChangeAfterPass,
    OrderingUnknown,
    ResultUnknown,
    PartialOutcomeCoverage,
    ArtifactLimitReached,
    LinkLimitReached,
    ContradictionLimitReached,
    EvidenceReferenceLimitReached,
}

/// Explicit bounded coverage for one scope's revision verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionVerificationCoverage {
    pub outcome_coverage: CoverageState,
    pub page_truncated: bool,
    pub outcome_truncated: bool,
    pub artifacts_truncated: bool,
    pub links_truncated: bool,
    pub contradictions_truncated: bool,
    pub contradiction_facts_truncated: bool,
    pub evidence_refs_truncated: bool,
    pub reasons: Vec<RevisionEvidenceGap>,
}

impl RevisionVerificationCoverage {
    pub fn is_complete(&self) -> bool {
        self.outcome_coverage == CoverageState::Complete
            && !self.page_truncated
            && !self.outcome_truncated
            && !self.artifacts_truncated
            && !self.links_truncated
            && !self.contradictions_truncated
            && !self.contradiction_facts_truncated
            && !self.evidence_refs_truncated
    }

    pub fn is_partial(&self) -> bool {
        !self.is_complete()
    }

    pub fn has_gap(&self, gap: RevisionEvidenceGap) -> bool {
        self.reasons.contains(&gap)
    }
}

/// Revision-aware verification facts for one exact scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopedRevisionVerification {
    pub scope: OutcomeScopeKey,
    pub snapshot_id: Option<ReadSnapshot>,
    pub outcome: Option<TurnOutcome>,
    /// Existing chronological verification status, unchanged.
    pub verification_status: VerificationStatus,
    pub verdict: RevisionVerdict,
    /// Latest recorded artifact revision observation for this exact scope.
    pub selected_artifact: Option<ArtifactRevision>,
    /// Selected artifact only when its origin is recorded and its revision is
    /// an explicit known token.
    pub exact_selected_artifact: Option<ArtifactRevision>,
    pub checks: Vec<RevisionCheckAssessment>,
    pub contradictions: Vec<CompletionContradiction>,
    pub evidence_refs: Vec<EvidenceReference>,
    pub coverage: RevisionVerificationCoverage,
    pub first_observed_at_unix_ns: u64,
    pub last_observed_at_unix_ns: u64,
}

/// Whole-page revision-aware verification reduction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionVerificationReduction {
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub scopes: Vec<ScopedRevisionVerification>,
    pub unresolved_links: usize,
    pub unattached_artifact_revisions: usize,
    pub unattached_links: usize,
}

impl RevisionVerificationReduction {
    pub fn scope(&self, scope: &OutcomeScopeKey) -> Option<&ScopedRevisionVerification> {
        self.scopes.iter().find(|entry| &entry.scope == scope)
    }

    pub fn verdict(&self, scope: &OutcomeScopeKey) -> Option<RevisionVerdict> {
        self.scope(scope).map(|entry| entry.verdict)
    }
}

/// Lightweight reviewer acknowledgement bound to one exact scope, snapshot and
/// selected artifact. It is not evidence and never changes verification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewerAcknowledgement {
    pub scope: OutcomeScopeKey,
    pub snapshot_id: Option<ReadSnapshot>,
    pub artifact: Option<ArtifactRevision>,
}

impl ReviewerAcknowledgement {
    pub fn for_verification(verification: &ScopedRevisionVerification) -> Self {
        Self {
            scope: verification.scope.clone(),
            snapshot_id: verification.snapshot_id,
            artifact: verification.selected_artifact.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcknowledgementState {
    NotAcknowledged,
    Acknowledged,
    StaleAcknowledgement,
}

/// Evidence status paired with a separate acknowledgement marker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcknowledgedRevisionVerification {
    pub verification: ScopedRevisionVerification,
    pub acknowledgement: AcknowledgementState,
}

/// Pair a verification result with a lightweight acknowledgement marker. The
/// verification value is returned unchanged in every case.
pub fn apply_reviewer_acknowledgement(
    verification: &ScopedRevisionVerification,
    acknowledgement: Option<&ReviewerAcknowledgement>,
) -> AcknowledgedRevisionVerification {
    let state = match acknowledgement {
        None => AcknowledgementState::NotAcknowledged,
        Some(acknowledgement) => {
            let scope_matches = acknowledgement.scope == verification.scope;
            let snapshot_matches = match (acknowledgement.snapshot_id, verification.snapshot_id) {
                (None, _) => true,
                (Some(acknowledged), Some(current)) => acknowledged == current,
                (Some(_), None) => false,
            };
            let artifact_matches =
                match (&acknowledgement.artifact, &verification.selected_artifact) {
                    (None, None) => true,
                    (Some(acknowledged), Some(current)) => {
                        acknowledged == current || acknowledged.same_revision(current)
                    }
                    _ => false,
                };
            if scope_matches && snapshot_matches && artifact_matches {
                AcknowledgementState::Acknowledged
            } else {
                AcknowledgementState::StaleAcknowledgement
            }
        }
    };
    AcknowledgedRevisionVerification {
        verification: verification.clone(),
        acknowledgement: state,
    }
}

/// Reduce admitted observations into revision-aware verification facts.
pub fn reduce_revision_verification(
    evidence: &[Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> RevisionVerificationReduction {
    let refs: Vec<&Observation> = evidence.iter().collect();
    let outcomes = reduce_verification_outcomes(&refs, snapshot_id, page_truncated);
    let artifacts = project_artifact_revisions(evidence, snapshot_id);
    let delegation = collect_delegation_evidence(evidence, snapshot_id);
    reduce_with_parts(&outcomes, &artifacts, &delegation)
}

/// Reduce already separated chronological outcomes and ER-04 artifact
/// projection. Same-session worker contradictions are detected from exact
/// worker scopes; explicit spawn/launch or cross-session relationship facts
/// require the observation-based entrypoint.
pub fn reduce_revision_verification_from_projection(
    outcomes: &VerificationOutcomeReduction,
    artifacts: &ArtifactRevisionProjection,
) -> RevisionVerificationReduction {
    reduce_with_parts(outcomes, artifacts, &[])
}

struct ScopeInputs<'a> {
    outcome: Option<&'a ScopedVerificationOutcome>,
    artifacts: Vec<ArtifactRevision>,
    links: Vec<ArtifactLinkEvidence>,
}

#[derive(Clone, Debug)]
struct DelegationEvidence {
    source_id: ExtensionId,
    parent_session_id: String,
    parent_worker_id: Option<String>,
    child_session_id: String,
    child_worker_id: Option<String>,
    fact: FactRef,
}

#[derive(Default)]
struct EvidenceCollector {
    refs: Vec<EvidenceReference>,
    truncated: bool,
}

impl EvidenceCollector {
    fn push(&mut self, kind: EvidenceReferenceKind, fact: &FactRef, role: EvidenceReferenceRole) {
        if self.refs.iter().any(|existing| {
            existing.kind == kind && existing.fact == *fact && existing.role == role
        }) {
            return;
        }
        if self.refs.len() >= MAX_REVISION_EVIDENCE_REFS {
            self.truncated = true;
            return;
        }
        self.refs.push(EvidenceReference {
            kind,
            fact: fact.clone(),
            role,
        });
    }
}

fn reduce_with_parts(
    outcomes: &VerificationOutcomeReduction,
    artifacts: &ArtifactRevisionProjection,
    delegation: &[DelegationEvidence],
) -> RevisionVerificationReduction {
    let mut inputs: BTreeMap<OutcomeScopeKey, ScopeInputs<'_>> = BTreeMap::new();
    for scoped in &outcomes.scopes {
        inputs.insert(
            scoped.scope.clone(),
            ScopeInputs {
                outcome: Some(scoped),
                artifacts: Vec::new(),
                links: Vec::new(),
            },
        );
    }
    let mut unattached_artifact_revisions = 0_usize;
    for artifact in &artifacts.artifact_revisions {
        match artifact.scope() {
            Some(scope) => inputs
                .entry(scope)
                .or_insert_with(|| ScopeInputs {
                    outcome: None,
                    artifacts: Vec::new(),
                    links: Vec::new(),
                })
                .artifacts
                .push(artifact.clone()),
            None => unattached_artifact_revisions += 1,
        }
    }
    let mut unattached_links = 0_usize;
    for link in &artifacts.links {
        match link.scope() {
            Some(scope) => inputs
                .entry(scope)
                .or_insert_with(|| ScopeInputs {
                    outcome: None,
                    artifacts: Vec::new(),
                    links: Vec::new(),
                })
                .links
                .push(link.clone()),
            None => unattached_links += 1,
        }
    }
    let failures_by_scope: BTreeMap<OutcomeScopeKey, Vec<FactRef>> = outcomes
        .scopes
        .iter()
        .map(|scoped| (scoped.scope.clone(), scope_failure_facts(scoped)))
        .collect();
    let snapshot_id = outcomes.snapshot_id;
    let scopes = inputs
        .into_iter()
        .map(|(scope, input)| {
            reduce_scope_revision(
                scope,
                input,
                outcomes.page_truncated,
                snapshot_id,
                &failures_by_scope,
                delegation,
            )
        })
        .collect();
    RevisionVerificationReduction {
        snapshot_id,
        page_truncated: outcomes.page_truncated,
        scopes,
        unresolved_links: artifacts.unresolved_links,
        unattached_artifact_revisions,
        unattached_links,
    }
}

fn reduce_scope_revision(
    scope: OutcomeScopeKey,
    mut input: ScopeInputs<'_>,
    page_truncated_global: bool,
    snapshot_id: Option<ReadSnapshot>,
    failures_by_scope: &BTreeMap<OutcomeScopeKey, Vec<FactRef>>,
    delegation: &[DelegationEvidence],
) -> ScopedRevisionVerification {
    let outcome = input.outcome;
    let (outcome_coverage, outcome_truncated, page_truncated) = match outcome {
        Some(scoped) => (
            scoped.coverage.state,
            scoped.coverage.state != CoverageState::Complete,
            scoped.coverage.page_truncated || page_truncated_global,
        ),
        None => (
            if page_truncated_global {
                CoverageState::Partial
            } else {
                CoverageState::Complete
            },
            false,
            page_truncated_global,
        ),
    };

    input
        .artifacts
        .sort_by(|left, right| fact_order(&left.fact).cmp(&fact_order(&right.fact)));
    let mut artifacts_truncated = false;
    if input.artifacts.len() > MAX_REVISION_ARTIFACTS_PER_SCOPE {
        artifacts_truncated = true;
        let drop_count = input.artifacts.len() - MAX_REVISION_ARTIFACTS_PER_SCOPE;
        input.artifacts.drain(..drop_count);
    }
    let selected_artifact = input.artifacts.last().cloned();
    let exact_selected_artifact = selected_artifact
        .as_ref()
        .filter(|artifact| artifact.origin.is_recorded() && artifact.known_revision().is_some())
        .cloned();

    input.links.sort_by(|left, right| {
        fact_order(&left.fact)
            .cmp(&fact_order(&right.fact))
            .then_with(|| basis_rank(left.basis).cmp(&basis_rank(right.basis)))
            .then_with(|| {
                link_artifact_order(&left.artifact).cmp(&link_artifact_order(&right.artifact))
            })
    });
    let mut links_truncated = false;
    if input.links.len() > MAX_REVISION_LINKS_PER_SCOPE {
        links_truncated = true;
        input.links.truncate(MAX_REVISION_LINKS_PER_SCOPE);
    }

    let input_complete = outcome_coverage == CoverageState::Complete
        && !outcome_truncated
        && !page_truncated
        && !artifacts_truncated
        && !links_truncated;

    let mut assessments = Vec::new();
    if let Some(scoped) = outcome {
        for latest in &scoped.latest_checks {
            assessments.push(assess_check(
                &scope,
                latest,
                &input.links,
                exact_selected_artifact.as_ref(),
                input_complete,
            ));
        }
    }

    let verification_status = outcome.map_or(VerificationStatus::Unknown, |scoped| {
        scoped.verification_status
    });
    let verdict = scope_verdict(&assessments, verification_status, input_complete);

    let mut contradictions: Vec<CompletionContradiction> = Vec::new();
    if let Some(scoped) = outcome
        && scoped
            .outcome
            .as_ref()
            .is_some_and(|entry| entry.state == OutcomeState::Completed)
    {
        for assessment in &assessments {
            if assessment.result == CheckResult::Failed {
                contradictions.push(CompletionContradiction {
                    kind: CompletionContradictionKind::FailedCheck,
                    check: Some(assessment.key.clone()),
                    worker_scope: None,
                    facts: vec![assessment.fact.clone()],
                    facts_truncated: false,
                });
            }
            if assessment.stale {
                let mut facts = vec![assessment.fact.clone()];
                facts.extend(assessment.changes_after.iter().cloned());
                let (facts, facts_truncated) = canonical_facts(facts, MAX_CONTRADICTION_FACTS);
                contradictions.push(CompletionContradiction {
                    kind: CompletionContradictionKind::StaleCheck,
                    check: Some(assessment.key.clone()),
                    worker_scope: None,
                    facts,
                    facts_truncated,
                });
            }
        }
        if assessments.is_empty()
            && input_complete
            && let Some(outcome_entry) = &scoped.outcome
        {
            contradictions.push(CompletionContradiction {
                kind: CompletionContradictionKind::NoApplicableCheck,
                check: None,
                worker_scope: None,
                facts: vec![outcome_entry.fact.clone()],
                facts_truncated: false,
            });
        }
        contradictions.extend(intermittent_check_contradictions(&scope, scoped));
        if let Some(outcome_entry) = &scoped.outcome {
            let mut lifecycle_failures: Vec<FactRef> = scoped
                .failures
                .iter()
                .filter(|failure| {
                    matches!(
                        failure.kind,
                        FailureKind::TurnFailed | FailureKind::TurnInterrupted
                    )
                })
                .map(|failure| failure.fact.clone())
                .collect();
            if !lifecycle_failures.is_empty() {
                lifecycle_failures.push(outcome_entry.fact.clone());
                let (facts, facts_truncated) =
                    canonical_facts(lifecycle_failures, MAX_CONTRADICTION_FACTS);
                contradictions.push(CompletionContradiction {
                    kind: CompletionContradictionKind::IntermittentAttempts,
                    check: None,
                    worker_scope: None,
                    facts,
                    facts_truncated,
                });
            }
        }
        for (child_scope, failure_facts) in failures_by_scope {
            if failure_facts.is_empty() || child_scope == &scope {
                continue;
            }
            let Some(delegation_facts) = delegated_child_evidence(&scope, child_scope, delegation)
            else {
                continue;
            };
            let mut facts = failure_facts.clone();
            facts.extend(delegation_facts);
            let (facts, facts_truncated) = canonical_facts(facts, MAX_CONTRADICTION_FACTS);
            contradictions.push(CompletionContradiction {
                kind: CompletionContradictionKind::FailedDelegatedWorker,
                check: None,
                worker_scope: Some(child_scope.clone()),
                facts,
                facts_truncated,
            });
        }
    }

    contradictions.sort_by(compare_contradictions);
    contradictions.dedup();
    let contradiction_facts_truncated = contradictions.iter().any(|entry| entry.facts_truncated);
    let mut contradictions_truncated = false;
    if contradictions.len() > MAX_REVISION_CONTRADICTIONS {
        contradictions.truncate(MAX_REVISION_CONTRADICTIONS);
        contradictions_truncated = true;
    }

    let mut collector = EvidenceCollector::default();
    if let Some(scoped) = outcome
        && let Some(outcome_entry) = &scoped.outcome
    {
        collector.push(
            EvidenceReferenceKind::Outcome,
            &outcome_entry.fact,
            EvidenceReferenceRole::Primary,
        );
    }
    for assessment in &assessments {
        collector.push(
            EvidenceReferenceKind::Check,
            &assessment.fact,
            EvidenceReferenceRole::Primary,
        );
    }
    if let Some(selected) = &selected_artifact {
        collector.push(
            EvidenceReferenceKind::ArtifactRevision,
            &selected.fact,
            EvidenceReferenceRole::Supporting,
        );
    }
    for assessment in &assessments {
        if let Some(linked) = &assessment.linked_artifact {
            collector.push(
                EvidenceReferenceKind::ArtifactRevision,
                &linked.fact,
                EvidenceReferenceRole::Supporting,
            );
        }
        for change in &assessment.changes_after {
            collector.push(
                EvidenceReferenceKind::Change,
                change,
                EvidenceReferenceRole::Contradicting,
            );
        }
    }
    if let Some(scoped) = outcome {
        for failure in &scoped.failures {
            collector.push(
                EvidenceReferenceKind::Failure,
                &failure.fact,
                EvidenceReferenceRole::Supporting,
            );
        }
    }
    for contradiction in &contradictions {
        if contradiction.kind == CompletionContradictionKind::FailedDelegatedWorker
            && let Some(child_scope) = &contradiction.worker_scope
            && let Some(child_failures) = failures_by_scope.get(child_scope)
        {
            for fact in &contradiction.facts {
                if child_failures
                    .iter()
                    .any(|failure| same_fact_identity(failure, fact))
                {
                    collector.push(
                        EvidenceReferenceKind::Failure,
                        fact,
                        EvidenceReferenceRole::Contradicting,
                    );
                }
            }
        }
    }
    let evidence_refs_truncated = collector.truncated;
    let evidence_refs = collector.refs;

    let mut reasons = Vec::new();
    if outcome_truncated || page_truncated || outcome_coverage != CoverageState::Complete {
        push_gap(&mut reasons, RevisionEvidenceGap::PartialOutcomeCoverage);
    }
    if artifacts_truncated {
        push_gap(&mut reasons, RevisionEvidenceGap::ArtifactLimitReached);
    }
    if links_truncated {
        push_gap(&mut reasons, RevisionEvidenceGap::LinkLimitReached);
    }
    if contradictions_truncated || contradiction_facts_truncated {
        push_gap(&mut reasons, RevisionEvidenceGap::ContradictionLimitReached);
    }
    if evidence_refs_truncated {
        push_gap(
            &mut reasons,
            RevisionEvidenceGap::EvidenceReferenceLimitReached,
        );
    }
    if assessments.is_empty() {
        if input_complete {
            push_gap(&mut reasons, RevisionEvidenceGap::NoRecordedCheck);
        }
    } else {
        if selected_artifact.is_none() {
            push_gap(
                &mut reasons,
                RevisionEvidenceGap::NoRecordedArtifactRevision,
            );
        } else if exact_selected_artifact.is_none() {
            push_gap(
                &mut reasons,
                RevisionEvidenceGap::SelectedArtifactRevisionNotExact,
            );
        }
        for assessment in &assessments {
            match assessment.link_state {
                RevisionLinkState::Exact => {
                    if !assessment.matches_selected_artifact {
                        push_gap(&mut reasons, RevisionEvidenceGap::LinkedDifferentRevision);
                    }
                }
                RevisionLinkState::NonExact => {
                    push_gap(&mut reasons, RevisionEvidenceGap::NonExactLink);
                }
                RevisionLinkState::Conflicting => {
                    push_gap(&mut reasons, RevisionEvidenceGap::ConflictingExactLinks);
                }
                RevisionLinkState::Missing => {
                    push_gap(&mut reasons, RevisionEvidenceGap::MissingExactLink);
                }
            }
            if assessment.stale {
                push_gap(&mut reasons, RevisionEvidenceGap::LaterChangeAfterPass);
            }
            if assessment.ordering_unknown {
                push_gap(&mut reasons, RevisionEvidenceGap::OrderingUnknown);
            }
            if assessment.result == CheckResult::Unknown {
                push_gap(&mut reasons, RevisionEvidenceGap::ResultUnknown);
            }
        }
    }

    let coverage = RevisionVerificationCoverage {
        outcome_coverage,
        page_truncated,
        outcome_truncated,
        artifacts_truncated,
        links_truncated,
        contradictions_truncated,
        contradiction_facts_truncated,
        evidence_refs_truncated,
        reasons,
    };
    let (first_observed_at_unix_ns, last_observed_at_unix_ns) = match outcome {
        Some(scoped) => (
            scoped.first_observed_at_unix_ns,
            scoped.last_observed_at_unix_ns,
        ),
        None => observed_range(&input.artifacts, &input.links),
    };

    ScopedRevisionVerification {
        scope,
        snapshot_id,
        outcome: outcome.and_then(|scoped| scoped.outcome.clone()),
        verification_status,
        verdict,
        selected_artifact,
        exact_selected_artifact,
        checks: assessments,
        contradictions,
        evidence_refs,
        coverage,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
    }
}

fn assess_check(
    scope: &OutcomeScopeKey,
    latest: &crate::verification_outcome::LatestCheckResult,
    links: &[ArtifactLinkEvidence],
    exact_selected_artifact: Option<&ArtifactRevision>,
    input_complete: bool,
) -> RevisionCheckAssessment {
    let matching: Vec<&ArtifactLinkEvidence> = links
        .iter()
        .filter(|link| same_fact_identity(&link.fact, &latest.fact))
        .collect();
    let mut exact_artifacts: Vec<ArtifactRevision> = Vec::new();
    let mut non_exact = false;
    for link in &matching {
        if let Some(artifact) = exact_link_artifact(link, scope) {
            if !exact_artifacts
                .iter()
                .any(|existing| existing.same_revision(&artifact))
            {
                exact_artifacts.push(artifact);
            }
        } else {
            non_exact = true;
        }
    }
    let (link_state, linked_artifact) = if matching.is_empty() {
        (RevisionLinkState::Missing, None)
    } else if non_exact {
        (RevisionLinkState::NonExact, None)
    } else if exact_artifacts.len() > 1 {
        (RevisionLinkState::Conflicting, None)
    } else if let Some(artifact) = exact_artifacts.into_iter().next() {
        (RevisionLinkState::Exact, Some(artifact))
    } else {
        (RevisionLinkState::NonExact, None)
    };
    let matches_selected_artifact = linked_artifact.as_ref().is_some_and(|artifact| {
        exact_selected_artifact.is_some_and(|selected| artifact.same_revision(selected))
    });
    let verdict = match latest.result {
        CheckResult::Failed => match (&link_state, matches_selected_artifact) {
            (RevisionLinkState::Exact, true) => CheckRevisionVerdict::FailedForRecordedRevision,
            (RevisionLinkState::Exact, false) => CheckRevisionVerdict::OtherRevision,
            _ => CheckRevisionVerdict::RevisionUnknown,
        },
        CheckResult::Passed => {
            if latest.stale {
                CheckRevisionVerdict::PassedBeforeLaterChange
            } else if latest.ordering_unknown {
                CheckRevisionVerdict::RevisionUnknown
            } else if link_state == RevisionLinkState::Exact {
                if matches_selected_artifact && input_complete {
                    CheckRevisionVerdict::PassedForRecordedRevision
                } else if !matches_selected_artifact {
                    CheckRevisionVerdict::OtherRevision
                } else {
                    CheckRevisionVerdict::RevisionUnknown
                }
            } else {
                CheckRevisionVerdict::RevisionUnknown
            }
        }
        CheckResult::Unknown => CheckRevisionVerdict::RevisionUnknown,
    };
    RevisionCheckAssessment {
        key: latest.key.clone(),
        result: latest.result,
        fact: latest.fact.clone(),
        stale: latest.stale,
        ordering_unknown: latest.ordering_unknown,
        changes_after: latest.changes_after.clone(),
        link_state,
        linked_artifact,
        matches_selected_artifact,
        verdict,
    }
}

fn exact_link_artifact(
    link: &ArtifactLinkEvidence,
    scope: &OutcomeScopeKey,
) -> Option<ArtifactRevision> {
    let artifact = link.exact_recorded_artifact()?;
    if !artifact.origin.is_recorded() || artifact.known_revision().is_none() {
        return None;
    }
    if artifact.scope().as_ref() != Some(scope) {
        return None;
    }
    Some(artifact.clone())
}

fn scope_verdict(
    assessments: &[RevisionCheckAssessment],
    verification_status: VerificationStatus,
    input_complete: bool,
) -> RevisionVerdict {
    if assessments.is_empty() {
        return if input_complete {
            RevisionVerdict::NoApplicableCheckRecorded
        } else {
            RevisionVerdict::RevisionOrCoverageUnknown
        };
    }
    match verification_status {
        VerificationStatus::Failed => {
            if assessments.iter().any(|assessment| {
                assessment.result == CheckResult::Failed
                    && assessment.verdict == CheckRevisionVerdict::FailedForRecordedRevision
            }) {
                RevisionVerdict::FailedForRecordedRevision
            } else {
                RevisionVerdict::RevisionOrCoverageUnknown
            }
        }
        VerificationStatus::Stale => RevisionVerdict::PassedBeforeLaterChange,
        VerificationStatus::Passed => {
            if input_complete
                && assessments.iter().all(|assessment| {
                    assessment.result == CheckResult::Passed
                        && assessment.verdict == CheckRevisionVerdict::PassedForRecordedRevision
                })
            {
                RevisionVerdict::PassedForRecordedRevision
            } else {
                RevisionVerdict::RevisionOrCoverageUnknown
            }
        }
        VerificationStatus::Unknown => RevisionVerdict::RevisionOrCoverageUnknown,
    }
}

fn intermittent_check_contradictions(
    scope: &OutcomeScopeKey,
    scoped: &ScopedVerificationOutcome,
) -> Vec<CompletionContradiction> {
    let mut attempts: BTreeMap<String, (Vec<FactRef>, Vec<FactRef>)> = BTreeMap::new();
    for check in &scoped.checks {
        let entry = attempts.entry(check.category.clone()).or_default();
        match check.result {
            CheckResult::Failed => entry.0.push(check.fact.clone()),
            CheckResult::Passed => entry.1.push(check.fact.clone()),
            CheckResult::Unknown => {}
        }
    }
    let mut contradictions = Vec::new();
    for (category, (failed, passed)) in attempts {
        if failed.is_empty() || passed.is_empty() {
            continue;
        }
        let mut facts = failed;
        facts.extend(passed);
        let (facts, facts_truncated) = canonical_facts(facts, MAX_CONTRADICTION_FACTS);
        contradictions.push(CompletionContradiction {
            kind: CompletionContradictionKind::IntermittentAttempts,
            check: Some(CheckScopeKey {
                scope: scope.clone(),
                check: category,
            }),
            worker_scope: None,
            facts,
            facts_truncated,
        });
    }
    contradictions
}

fn scope_failure_facts(scoped: &ScopedVerificationOutcome) -> Vec<FactRef> {
    let mut facts: Vec<FactRef> = Vec::new();
    for failure in &scoped.failures {
        if !facts
            .iter()
            .any(|existing| same_fact_identity(existing, &failure.fact))
        {
            facts.push(failure.fact.clone());
        }
    }
    if let Some(outcome) = &scoped.outcome
        && outcome.state.is_failure()
        && !facts
            .iter()
            .any(|existing| same_fact_identity(existing, &outcome.fact))
    {
        facts.push(outcome.fact.clone());
    }
    if facts.is_empty() && scoped.verification_status == VerificationStatus::Failed {
        for latest in &scoped.latest_checks {
            if latest.result == CheckResult::Failed
                && !facts
                    .iter()
                    .any(|existing| same_fact_identity(existing, &latest.fact))
            {
                facts.push(latest.fact.clone());
            }
        }
    }
    facts
}

fn collect_delegation_evidence(
    evidence: &[Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> Vec<DelegationEvidence> {
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for row in evidence {
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut ordered: Vec<&Observation> = latest.into_values().collect();
    ordered.sort_unstable_by_key(|row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    let mut delegation = Vec::new();
    for row in ordered {
        if row.identity.scope != ObservationScope::Session {
            continue;
        }
        let Some(session_id) = row
            .identity
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let parent_worker = clean_optional(row.identity.worker_id.as_deref());
        let fact = FactRef::from_observation(row, snapshot_id);
        let anchored_worker_fact = row
            .identity
            .turn_id
            .as_deref()
            .is_some_and(|turn| !turn.is_empty())
            && row
                .identity
                .operation_id
                .as_deref()
                .is_some_and(|operation| !operation.is_empty());
        match &row.kind {
            ObservationKind::WorkerSpawn(spawn)
                if anchored_worker_fact && spawn.is_valid_for(parent_worker.as_deref()) =>
            {
                delegation.push(DelegationEvidence {
                    source_id: row.harness_id.clone(),
                    parent_session_id: session_id.to_owned(),
                    parent_worker_id: parent_worker,
                    child_session_id: session_id.to_owned(),
                    child_worker_id: Some(spawn.child_worker_id.clone()),
                    fact,
                });
            }
            ObservationKind::WorkerLaunch(launch)
                if anchored_worker_fact && launch.is_valid_for(parent_worker.as_deref()) =>
            {
                delegation.push(DelegationEvidence {
                    source_id: row.harness_id.clone(),
                    parent_session_id: session_id.to_owned(),
                    parent_worker_id: parent_worker,
                    child_session_id: session_id.to_owned(),
                    child_worker_id: Some(launch.child_worker_id.clone()),
                    fact,
                });
            }
            ObservationKind::Relationship {
                relationship_kind: RelationshipKind::Delegated,
                parent_session_id,
            } if !parent_session_id.is_empty() && parent_session_id != session_id => {
                delegation.push(DelegationEvidence {
                    source_id: row.harness_id.clone(),
                    parent_session_id: parent_session_id.clone(),
                    parent_worker_id: None,
                    child_session_id: session_id.to_owned(),
                    child_worker_id: None,
                    fact,
                });
            }
            _ => {}
        }
    }
    delegation
}

fn delegated_child_evidence(
    parent: &OutcomeScopeKey,
    child: &OutcomeScopeKey,
    delegation: &[DelegationEvidence],
) -> Option<Vec<FactRef>> {
    if child == parent || child.source_id != parent.source_id {
        return None;
    }
    let implicit_same_session = parent.worker_id.is_none()
        && child.session_id == parent.session_id
        && child.worker_id.is_some();
    let mut matched = implicit_same_session;
    let mut facts: Vec<FactRef> = Vec::new();
    for evidence in delegation {
        if evidence.source_id != parent.source_id {
            continue;
        }
        let matches = if evidence.child_worker_id.is_some() {
            evidence.parent_session_id == parent.session_id
                && evidence.child_session_id == child.session_id
                && evidence.parent_worker_id == parent.worker_id
                && evidence.child_worker_id == child.worker_id
        } else {
            parent.worker_id.is_none()
                && evidence.parent_session_id == parent.session_id
                && evidence.child_session_id == child.session_id
        };
        if matches {
            matched = true;
            if !facts
                .iter()
                .any(|existing| same_fact_identity(existing, &evidence.fact))
            {
                facts.push(evidence.fact.clone());
            }
        }
    }
    matched.then_some(facts)
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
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
    let time = fact.observed_at_unix_ns.filter(|time| *time != 0);
    (
        time.is_some(),
        time.unwrap_or(0),
        fact.event_id.as_str(),
        fact.revision,
    )
}

fn fact_sort_key(fact: &FactRef) -> (bool, u64, String, u32, String) {
    let time = fact.observed_at_unix_ns.filter(|time| *time != 0);
    (
        time.is_some(),
        time.unwrap_or(0),
        fact.event_id.clone(),
        fact.revision,
        fact.operation_id.clone().unwrap_or_default(),
    )
}

fn basis_rank(basis: EvidenceBasis) -> u8 {
    match basis {
        EvidenceBasis::Recorded => 0,
        EvidenceBasis::InferredFromScope => 1,
        EvidenceBasis::Unknown => 2,
        EvidenceBasis::Withheld => 3,
    }
}

fn link_artifact_order(value: &SummaryValue<ArtifactRevision>) -> (u8, bool, u64, &str, u32) {
    match value {
        SummaryValue::Known(artifact) => {
            let (known, time, event, revision) = fact_order(&artifact.fact);
            (1, known, time, event, revision)
        }
        _ => (0, false, 0, "", 0),
    }
}

fn canonical_facts(mut facts: Vec<FactRef>, max: usize) -> (Vec<FactRef>, bool) {
    let mut unique: Vec<FactRef> = Vec::new();
    for fact in facts.drain(..) {
        if !unique
            .iter()
            .any(|existing| same_fact_identity(existing, &fact))
        {
            unique.push(fact);
        }
    }
    unique.sort_by(|left, right| {
        fact_order(left)
            .cmp(&fact_order(right))
            .then_with(|| left.operation_id.cmp(&right.operation_id))
    });
    let truncated = unique.len() > max;
    if truncated {
        unique.truncate(max);
    }
    (unique, truncated)
}

fn compare_contradictions(
    left: &CompletionContradiction,
    right: &CompletionContradiction,
) -> Ordering {
    left.kind
        .cmp(&right.kind)
        .then_with(|| left.check.cmp(&right.check))
        .then_with(|| left.worker_scope.cmp(&right.worker_scope))
        .then_with(|| {
            left.facts
                .iter()
                .map(fact_sort_key)
                .cmp(right.facts.iter().map(fact_sort_key))
        })
        .then_with(|| left.facts_truncated.cmp(&right.facts_truncated))
}

fn observed_range(artifacts: &[ArtifactRevision], links: &[ArtifactLinkEvidence]) -> (u64, u64) {
    let mut first: Option<u64> = None;
    let mut last: Option<u64> = None;
    for time in artifacts
        .iter()
        .filter_map(|artifact| artifact.fact.observed_at_unix_ns)
        .chain(
            links
                .iter()
                .filter_map(|link| link.fact.observed_at_unix_ns),
        )
        .filter(|time| *time != 0)
    {
        first = Some(first.map_or(time, |value| value.min(time)));
        last = Some(last.map_or(time, |value| value.max(time)));
    }
    (first.unwrap_or(0), last.unwrap_or(0))
}

fn push_gap(reasons: &mut Vec<RevisionEvidenceGap>, gap: RevisionEvidenceGap) {
    if !reasons.contains(&gap) && reasons.len() < MAX_REVISION_GAP_REASONS {
        reasons.push(gap);
    }
}

#[cfg(test)]
mod tests;
