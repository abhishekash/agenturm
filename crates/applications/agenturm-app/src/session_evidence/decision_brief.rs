//! Evidence-backed completion brief for one exact owner.
//!
//! This projection combines the kernel decision verdict, failed-attempt
//! incidents, revision-aware verification facts and (optionally) the existing
//! review receipt presentation into one bounded, plain-language completion
//! brief.
//!
//! It is strictly retained-evidence only: it never reads Git, files, a
//! provider transcript or current worktree state and never attests that the
//! present checkout or a release is verified. Kernel facts are authoritative;
//! receipt text is used for consistency checks and chronology enrichment and
//! never overrides missing exact artifact links.
//!
//! The brief leads with the latest consequential change, keeps relevant
//! checks and linked recovery attempts separate from chronological staleness,
//! surfaces an unresolved contradiction and recommends exactly one next step.
//! Exact artifact match, timing-only evidence and unknown linkage stay
//! distinct, and a plain-language mismatch never requires reading references.

#![allow(dead_code)] // Public brief vocabulary is consumed by later integration.

use std::collections::{BTreeMap, BTreeSet};

use crate::session_evidence::incidents::{self, IncidentPage, IncidentTarget, RecoveryBlocker};
use crate::session_evidence::summary::priority::{self, PriorityKind};
use crate::session_evidence::work_log;
use agenturm_kernel::decision_incidents::{
    DecisionIncident, DecisionIncidentReduction, IncidentAttempt, IncidentResult, IncidentSignal,
    IncidentState,
};
use agenturm_kernel::decision_verdict::{
    DecisionArtifactBinding, DecisionCheck, DecisionCheckChronology, DecisionCoverage,
    DecisionVerdict, DecisionVerdictReduction, DecisionVerificationState, reduce_decision_verdicts,
};
use agenturm_kernel::evidence_contracts::{
    ArtifactRevision, ArtifactRevisionOrigin, CaptureCoverage, CaptureState, EvidenceReference,
    EvidenceReferenceKind, fact_scope,
};
use agenturm_kernel::revision_verification::{
    CheckRevisionVerdict, CompletionContradiction, CompletionContradictionKind,
    RevisionCheckAssessment, RevisionEvidenceGap, RevisionLinkState, RevisionVerdict,
    RevisionVerificationReduction, ScopedRevisionVerification, reduce_revision_verification,
};
use agenturm_kernel::turn_lifecycle::reduce_turn_lifecycles;
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{
    ActionResult, ActionSummary, ChangeEvidence, CheckResult, FactRef, OutcomeState,
    ReportedChangesSummary, SummaryValue, UsageSummary, VerificationStatus, VerificationSummary,
    WorkActionKind, WorkSummary,
};
use agenturm_kernel::{
    ExtensionId, MetricRow, Observation, ObservationKind, ObservationScope, ReadSnapshot,
};
use agenturm_ui::work_log::{WorkAgent, WorkLogAction, WorkLogEntry, WorkLogResult};

use crate::review_receipt::revision::{
    ArtifactPresentation, ReceiptRevisionPresentation, RecordedSequenceEntry,
    RevisionScopePresentation, ScopeIdentity,
};

pub(crate) const MAX_BRIEF_CHECKS: usize = 16;
pub(crate) const MAX_BRIEF_INCIDENTS: usize = 16;
pub(crate) const MAX_BRIEF_CHRONOLOGY: usize = 32;
pub(crate) const MAX_BRIEF_CONFLICTS: usize = 8;

pub(crate) const BRIEF_LIMITATION: &str =
    "Retained recorded evidence only; the present checkout, worktree or release is not verified.";
pub(crate) const BRIEF_UNRECORDED_LIMITATION: &str =
    "Unrecorded work outside the retained evidence remains unknown.";

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

fn clean_label(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= 128 {
        trimmed.to_owned()
    } else {
        trimmed.chars().take(128).collect()
    }
}

fn clean_text(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn safe_reason_code(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        }))
    .then(|| value.to_owned())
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

fn fact_in_owner(fact: &FactRef, owner: &OutcomeScopeKey) -> bool {
    fact_scope(fact).as_ref() == Some(owner)
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FactKey {
    source_id: String,
    session_id: Option<String>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    event_id: String,
    revision: u32,
}

impl FactKey {
    fn from_fact(fact: &FactRef) -> Self {
        Self {
            source_id: fact.source_id.as_str().to_owned(),
            session_id: clean_optional(fact.session_id.as_deref()),
            worker_id: clean_optional(fact.worker_id.as_deref()),
            turn_id: clean_optional(fact.turn_id.as_deref()),
            operation_id: clean_optional(fact.operation_id.as_deref()),
            event_id: fact.event_id.clone(),
            revision: fact.revision,
        }
    }
}

fn push_owner_fact(facts: &mut Vec<FactRef>, fact: &FactRef, owner: &OutcomeScopeKey) {
    if !fact_in_owner(fact, owner) {
        return;
    }
    if facts
        .iter()
        .any(|existing| same_fact_identity(existing, fact))
    {
        return;
    }
    facts.push(fact.clone());
}

fn check_result_label(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Passed => "passed",
        CheckResult::Failed => "failed",
        CheckResult::Unknown => "result unknown",
    }
}

fn outcome_state_label(state: OutcomeState) -> &'static str {
    match state {
        OutcomeState::Running => "running",
        OutcomeState::Completed => "completed",
        OutcomeState::Failed => "failed",
        OutcomeState::Interrupted => "interrupted",
        OutcomeState::Paused => "paused",
        OutcomeState::Unknown => "unknown",
    }
}

fn origin_label(origin: ArtifactRevisionOrigin) -> &'static str {
    match origin {
        ArtifactRevisionOrigin::ProducerDeclared => "producer_declared",
        ArtifactRevisionOrigin::AuthorizedWorkspaceCapture => "authorized_workspace_capture",
        ArtifactRevisionOrigin::Unknown => "unknown",
        ArtifactRevisionOrigin::Withheld => "withheld",
    }
}

fn gap_label(gap: RevisionEvidenceGap) -> &'static str {
    match gap {
        RevisionEvidenceGap::NoRecordedCheck => "no_recorded_check",
        RevisionEvidenceGap::NoRecordedArtifactRevision => "no_recorded_artifact_revision",
        RevisionEvidenceGap::SelectedArtifactRevisionNotExact => {
            "selected_artifact_revision_not_exact"
        }
        RevisionEvidenceGap::MissingExactLink => "missing_exact_link",
        RevisionEvidenceGap::NonExactLink => "non_exact_link",
        RevisionEvidenceGap::ConflictingExactLinks => "conflicting_exact_links",
        RevisionEvidenceGap::LinkedDifferentRevision => "linked_different_revision",
        RevisionEvidenceGap::LaterChangeAfterPass => "later_change_after_pass",
        RevisionEvidenceGap::OrderingUnknown => "ordering_unknown",
        RevisionEvidenceGap::ResultUnknown => "result_unknown",
        RevisionEvidenceGap::PartialOutcomeCoverage => "partial_outcome_coverage",
        RevisionEvidenceGap::ArtifactLimitReached => "artifact_limit_reached",
        RevisionEvidenceGap::LinkLimitReached => "link_limit_reached",
        RevisionEvidenceGap::ContradictionLimitReached => "contradiction_limit_reached",
        RevisionEvidenceGap::EvidenceReferenceLimitReached => "evidence_reference_limit_reached",
    }
}

fn category_phrase(category: Option<&str>) -> String {
    match category {
        Some(category) if !category.is_empty() => format!("check '{category}'"),
        _ => "the check".to_owned(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefArtifact {
    pub artifact_kind: String,
    pub revision_state: &'static str,
    pub revision: Option<String>,
    pub origin: ArtifactRevisionOrigin,
    pub fact: FactRef,
}

impl BriefArtifact {
    fn from_kernel(artifact: &ArtifactRevision) -> Self {
        let (revision_state, revision) = match &artifact.revision {
            SummaryValue::Known(token) => ("known", Some(clean_label(token.as_str()))),
            SummaryValue::Partial(token) => ("partial", Some(clean_label(token.as_str()))),
            SummaryValue::Absent => ("absent", None),
            SummaryValue::Unknown => ("unknown", None),
            SummaryValue::Withheld => ("withheld", None),
            SummaryValue::NotApplicable => ("not_applicable", None),
        };
        Self {
            artifact_kind: clean_label(artifact.artifact_kind.as_str()),
            revision_state,
            revision,
            origin: artifact.origin,
            fact: artifact.fact.clone(),
        }
    }

    pub(crate) fn is_exact_recorded(&self) -> bool {
        self.revision_state == "known" && self.origin.is_recorded()
    }

    pub(crate) fn origin_label(&self) -> &'static str {
        origin_label(self.origin)
    }

    pub(crate) fn label(&self) -> String {
        let revision = match (&self.revision, self.revision_state) {
            (Some(token), "known") => token.clone(),
            (Some(token), state) => format!("{token} ({state})"),
            (None, state) => format!("<{state}>"),
        };
        format!(
            "{} revision {} ({})",
            self.artifact_kind,
            revision,
            self.origin_label()
        )
    }

    fn same_exact_revision(&self, other: &Self) -> bool {
        self.is_exact_recorded()
            && other.is_exact_recorded()
            && self.artifact_kind == other.artifact_kind
            && self.revision == other.revision
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewedArtifactBrief {
    pub selected: Option<BriefArtifact>,
    pub exact: Option<BriefArtifact>,
    pub explanation: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReviewedArtifactMatch {
    Exact {
        reviewed: BriefArtifact,
        linked: Option<BriefArtifact>,
    },
    DifferentRevision {
        reviewed: Option<BriefArtifact>,
        linked: Option<BriefArtifact>,
    },
    ConflictingOrNotExact,
    TimingOnly {
        reviewed: Option<BriefArtifact>,
        linked: Option<BriefArtifact>,
    },
    Unknown {
        reviewed: Option<BriefArtifact>,
    },
}

impl ReviewedArtifactMatch {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Exact { .. } => "exact_recorded_artifact_match",
            Self::DifferentRevision { .. } => "different_revision",
            Self::ConflictingOrNotExact => "conflicting_or_non_exact_link",
            Self::TimingOnly { .. } => "timing_only",
            Self::Unknown { .. } => "unknown",
        }
    }

    pub(crate) fn is_exact(&self) -> bool {
        matches!(self, Self::Exact { .. })
    }

    pub(crate) fn plain_language(&self) -> String {
        match self {
            Self::Exact { reviewed, .. } => format!(
                "The check explicitly matches the reviewed {}; this is a retained recording, not a current worktree attestation.",
                reviewed.label()
            ),
            Self::DifferentRevision {
                reviewed: Some(reviewed),
                linked: Some(linked),
            } => format!(
                "The check is linked to {} but the reviewed artifact is {}; the check does not match the reviewed artifact.",
                linked.label(),
                reviewed.label()
            ),
            Self::DifferentRevision {
                reviewed: Some(reviewed),
                linked: None,
            } => format!(
                "The check does not name the reviewed {}; the reviewed artifact does not match the check.",
                reviewed.label()
            ),
            Self::DifferentRevision { .. } => {
                "The check is linked to a different artifact than the reviewed artifact.".into()
            }
            Self::ConflictingOrNotExact => {
                "The recorded artifact link is conflicting, inferred or otherwise not exact, so the check is not an exact match for the reviewed artifact.".into()
            }
            Self::TimingOnly {
                reviewed: Some(reviewed),
                ..
            } => format!(
                "No recorded artifact link matches the check; only timing within this scope is known relative to the reviewed {}.",
                reviewed.label()
            ),
            Self::TimingOnly { .. } => {
                "No recorded artifact link matches the check; only timing within this scope is known.".into()
            }
            Self::Unknown {
                reviewed: Some(reviewed),
            } => format!(
                "No exact artifact link or usable timing ties the check to the reviewed {}.",
                reviewed.label()
            ),
            Self::Unknown { reviewed: None } => {
                "No exact artifact link or usable timing ties the check to a reviewed artifact.".into()
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefCheck {
    pub category: String,
    pub result: CheckResult,
    pub fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub latest: bool,
    pub binding: DecisionArtifactBinding,
    pub chronology: DecisionCheckChronology,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub changes_after: Vec<FactRef>,
    pub failures_after: Vec<FactRef>,
    pub revision_verdict: Option<CheckRevisionVerdict>,
    pub link_state: Option<RevisionLinkState>,
    pub matches_reviewed_artifact: bool,
    pub artifact_match: ReviewedArtifactMatch,
    pub explanation: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefAttempt {
    pub outcome: IncidentResult,
    pub fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub plain_language: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefRecoveredAttempt {
    pub incident_original_fact: FactRef,
    pub attempt: BriefAttempt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefIncident {
    pub state: IncidentState,
    pub original_outcome: IncidentResult,
    pub original_fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub later_attempts: Vec<BriefAttempt>,
    pub later_attempts_truncated: bool,
    pub evidence: Vec<EvidenceReference>,
    pub evidence_truncated: bool,
    pub plain_language: String,
    /// Safe operation label when the recorded signals prove one exactly; never
    /// a raw command, path, prompt or tool payload.
    pub operation: Option<String>,
    /// Exact operation identity retained separately from its safe label.
    pub operation_id: Option<String>,
    /// Best known safe cause once the incidents projection supplies one.
    /// Unestablished causes stay absent instead of being inferred.
    pub cause: Option<String>,
    /// Typed exact target from D's evidence-aware incident projection. Present
    /// only while recovery is unresolved after conservative guards.
    pub target: Option<BriefTarget>,
    /// Denied/private result whose action stays local without private reveal.
    pub local_only: bool,
    /// Why a linked later pass was not accepted as recovery, when rejected.
    pub blocker: Option<RecoveryBlocker>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefRecordedValueState {
    Known,
    Partial,
    Absent,
    Unknown,
    Withheld,
    NotApplicable,
}

impl BriefRecordedValueState {
    fn label(self) -> &'static str {
        match self {
            Self::Known => "known",
            Self::Partial => "partial",
            Self::Absent => "absent",
            Self::Unknown => "unknown",
            Self::Withheld => "withheld",
            Self::NotApplicable => "not_applicable",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefLifecycle {
    pub value_state: BriefRecordedValueState,
    pub state: Option<OutcomeState>,
    pub reason_code: Option<String>,
    pub fact: Option<FactRef>,
    pub plain_language: String,
    pub missing_cause_explanation: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefChangeKind {
    ReportedChange,
    ArtifactRevision,
}

impl BriefChangeKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ReportedChange => "reported_change",
            Self::ArtifactRevision => "artifact_revision",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BriefChangeRelation {
    AfterPassingCheck { check_category: Option<String> },
    BeforePassingCheck { check_category: Option<String> },
    OrderingUnknown,
    NoPassingCheck,
    ArtifactDiffersFromPassingCheck { check_category: Option<String> },
}

impl BriefChangeRelation {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::AfterPassingCheck { .. } => "after_passing_check",
            Self::BeforePassingCheck { .. } => "before_passing_check",
            Self::OrderingUnknown => "ordering_unknown",
            Self::NoPassingCheck => "no_passing_check",
            Self::ArtifactDiffersFromPassingCheck { .. } => "artifact_differs_from_passing_check",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefChange {
    pub kind: BriefChangeKind,
    pub fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub relation: BriefChangeRelation,
    pub plain_language: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefConflictKind {
    FailedCheck,
    StaleCheck,
    FailedDelegatedWorker,
    NoApplicableCheck,
    IntermittentAttempts,
    LaterChangeAfterPass,
    LifecycleFailure,
    UnresolvedFailureIncident,
    ArtifactMismatch,
    ReceiptClaimConflict,
    MissingOrdering,
    MissingExactLink,
}

impl BriefConflictKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::FailedCheck => "failed_check",
            Self::StaleCheck => "stale_check",
            Self::FailedDelegatedWorker => "failed_delegated_worker",
            Self::NoApplicableCheck => "no_applicable_check",
            Self::IntermittentAttempts => "intermittent_attempts",
            Self::LaterChangeAfterPass => "later_change_after_pass",
            Self::LifecycleFailure => "lifecycle_failure",
            Self::UnresolvedFailureIncident => "unresolved_failure_incident",
            Self::ArtifactMismatch => "artifact_mismatch",
            Self::ReceiptClaimConflict => "receipt_claim_conflict",
            Self::MissingOrdering => "missing_ordering",
            Self::MissingExactLink => "missing_exact_link",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::FailedCheck => 0,
            Self::StaleCheck => 1,
            Self::LaterChangeAfterPass => 2,
            Self::NoApplicableCheck => 3,
            Self::FailedDelegatedWorker => 4,
            Self::IntermittentAttempts => 5,
            Self::LifecycleFailure => 6,
            Self::UnresolvedFailureIncident => 7,
            Self::ArtifactMismatch => 8,
            Self::ReceiptClaimConflict => 9,
            Self::MissingOrdering => 10,
            Self::MissingExactLink => 11,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefConflict {
    pub kind: BriefConflictKind,
    pub check_category: Option<String>,
    pub worker_scope: Option<OutcomeScopeKey>,
    pub facts: Vec<FactRef>,
    pub facts_truncated: bool,
    pub plain_language: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefMissingCauseKind {
    NoEvidence,
    NoRevisionFacts,
    NoRecordedCheck,
    ChecksUnsupported,
    PartialCapture,
    OrderingUnknown,
    ResultUnknown,
    NoRecordedArtifact,
    ArtifactRevisionNotExact,
    LinkConflicting,
    LinkMissing,
    TimingOnly,
    LinkedDifferentRevision,
    LaterChangeAfterPass,
    LifecycleFailureCauseMissing,
    ReceiptConflict,
}

impl BriefMissingCauseKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NoEvidence => "no_evidence",
            Self::NoRevisionFacts => "no_revision_facts",
            Self::NoRecordedCheck => "no_recorded_check",
            Self::ChecksUnsupported => "checks_unsupported",
            Self::PartialCapture => "partial_capture",
            Self::OrderingUnknown => "ordering_unknown",
            Self::ResultUnknown => "result_unknown",
            Self::NoRecordedArtifact => "no_recorded_artifact",
            Self::ArtifactRevisionNotExact => "artifact_revision_not_exact",
            Self::LinkConflicting => "link_conflicting",
            Self::LinkMissing => "link_missing",
            Self::TimingOnly => "timing_only",
            Self::LinkedDifferentRevision => "linked_different_revision",
            Self::LaterChangeAfterPass => "later_change_after_pass",
            Self::LifecycleFailureCauseMissing => "lifecycle_failure_cause_missing",
            Self::ReceiptConflict => "receipt_conflict",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefCause {
    pub kind: BriefMissingCauseKind,
    pub explanation: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefNextStepKind {
    ReviewRecordedRevisionEvidence,
    ReRunAfterLatestChange,
    InspectFailedCheck,
    InspectRecordedFailure,
    EstablishOrdering,
    LinkCheckToReviewedArtifact,
    RecordApplicableCheck,
    ReloadPartialEvidence,
    ResolveConflictingClaims,
    InspectUnsupportedChecks,
    LoadExactOwnerEvidence,
}

impl BriefNextStepKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ReviewRecordedRevisionEvidence => "review_recorded_revision_evidence",
            Self::ReRunAfterLatestChange => "rerun_after_latest_change",
            Self::InspectFailedCheck => "inspect_failed_check",
            Self::InspectRecordedFailure => "inspect_recorded_failure",
            Self::EstablishOrdering => "establish_ordering",
            Self::LinkCheckToReviewedArtifact => "link_check_to_reviewed_artifact",
            Self::RecordApplicableCheck => "record_applicable_check",
            Self::ReloadPartialEvidence => "reload_partial_evidence",
            Self::ResolveConflictingClaims => "resolve_conflicting_claims",
            Self::InspectUnsupportedChecks => "inspect_unsupported_checks",
            Self::LoadExactOwnerEvidence => "load_exact_owner_evidence",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefNextStep {
    pub kind: BriefNextStepKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefChronologyKind {
    Check,
    Change,
    ArtifactRevision,
    Lifecycle,
    Failure,
    Attempt,
    Other,
}

impl BriefChronologyKind {
    fn label(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Change => "change",
            Self::ArtifactRevision => "artifact_revision",
            Self::Lifecycle => "lifecycle",
            Self::Failure => "failure",
            Self::Attempt => "attempt",
            Self::Other => "other",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Check => 0,
            Self::Change => 1,
            Self::ArtifactRevision => 2,
            Self::Lifecycle => 3,
            Self::Failure => 4,
            Self::Attempt => 5,
            Self::Other => 6,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefChronologyEntry {
    pub kind: BriefChronologyKind,
    pub fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub order_known: bool,
    pub plain_language: String,
    pub receipt_summary: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompletionBriefStatus {
    NoEvidence,
    Failed,
    LaterChangeWarning,
    UnknownOrdering,
    ChecksUnsupported,
    PartialCapture,
    NoApplicableCheck,
    ConflictingClaims,
    RecordedRevisionPass,
    Unverified,
}

impl CompletionBriefStatus {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::NoEvidence => "no_evidence",
            Self::Failed => "failed",
            Self::LaterChangeWarning => "later_change_warning",
            Self::UnknownOrdering => "unknown_ordering",
            Self::ChecksUnsupported => "checks_unsupported",
            Self::PartialCapture => "partial_capture",
            Self::NoApplicableCheck => "no_applicable_check",
            Self::ConflictingClaims => "conflicting_claims",
            Self::RecordedRevisionPass => "recorded_revision_pass",
            Self::Unverified => "unverified",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefVerification {
    pub decision_state: Option<DecisionVerificationState>,
    pub revision_verdict: Option<RevisionVerdict>,
    pub verification_status: Option<VerificationStatus>,
    pub exact_recorded_revision_verdict: bool,
    pub current_worktree_verified: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefReceiptCheck {
    pub available: bool,
    pub matched_scope: bool,
    pub receipt_verdict: Option<&'static str>,
    pub kernel_verdict: Option<&'static str>,
    pub agrees_with_kernel: Option<bool>,
    pub receipt_next_action: Option<String>,
    pub historical: bool,
    pub page_truncated: bool,
    pub coverage_complete: Option<bool>,
    pub unresolved_links: usize,
    pub unattached_artifact_revisions: usize,
    pub unattached_links: usize,
    pub recorded_sequence_entries: usize,
    pub matched_sequence_entries: usize,
    pub unmatched_later_change_warning: Option<String>,
    pub conflict: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefCoverage {
    pub complete: bool,
    pub partial: bool,
    pub page_truncated: bool,
    pub verdict_partial: bool,
    pub revision_partial: bool,
    pub incidents_partial: bool,
    pub receipt_historical: bool,
    pub receipt_page_truncated: bool,
    pub receipt_partial: bool,
    pub checks_truncated: bool,
    pub chronology_truncated: bool,
    pub conflicts_truncated: bool,
    pub reasons: Vec<&'static str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompletionBrief {
    pub scope: OutcomeScopeKey,
    pub snapshot_id: Option<ReadSnapshot>,
    pub status: CompletionBriefStatus,
    pub headline: String,
    pub mismatch_summary: Option<String>,
    pub latest_change: Option<BriefChange>,
    pub reviewed_artifact: ReviewedArtifactBrief,
    pub checks: Vec<BriefCheck>,
    pub incidents: Vec<BriefIncident>,
    pub recovered_attempts: Vec<BriefRecoveredAttempt>,
    pub unresolved_contradiction: Option<BriefConflict>,
    pub conflicts: Vec<BriefConflict>,
    pub next_step: BriefNextStep,
    pub lifecycle: BriefLifecycle,
    pub verification: BriefVerification,
    pub chronology: Vec<BriefChronologyEntry>,
    pub chronology_order_known: bool,
    pub chronology_truncated: bool,
    pub missing_cause: Option<BriefCause>,
    pub receipt: BriefReceiptCheck,
    pub coverage: BriefCoverage,
    pub limitations: Vec<&'static str>,
    /// Observed work facts projected from admitted observations only, never
    /// private content, and kept separate from agent completion claims.
    pub observed: ObservedWork,
}

/// One named check observed from admitted evidence. Staleness is a
/// qualification, never a clean pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedCheck {
    pub name: String,
    pub operation: Option<String>,
    pub result: CheckResult,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub event_id: String,
    pub revision: u32,
    pub operation_id: Option<String>,
}

impl ObservedCheck {
    fn text(&self) -> String {
        let base = match self.result {
            CheckResult::Passed => format!("{} passed", self.name),
            CheckResult::Failed => format!("{} failed", self.name),
            CheckResult::Unknown => format!("{} result unknown", self.name),
        };
        if self.stale {
            format!("{base} before a later change · stale")
        } else if self.ordering_unknown {
            format!("{base} · order with later change unknown")
        } else {
            base
        }
    }
}

/// One named observed action with exact identity, used to keep names on
/// failures and stale checks without exposing private content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedNamedAction {
    pub name: String,
    pub operation: Option<String>,
    pub action: WorkLogAction,
    pub result: WorkLogResult,
    pub event_id: String,
    pub revision: u32,
    pub operation_id: Option<String>,
}

impl ObservedNamedAction {
    fn matches_fact(&self, event_id: &str, revision: u32, operation_id: Option<&str>) -> bool {
        (self.event_id == event_id && self.revision == revision)
            || (operation_id.is_some() && self.operation_id.as_deref() == operation_id)
    }
}

/// Exact route for the fallback contextual action when no stronger concern
/// owns the lead target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservedRoute {
    pub kind: BriefTargetKind,
    pub fact: FactRef,
}

/// Small observed-work projection independent of private content reads.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ObservedWork {
    pub last_action: Option<String>,
    pub last_action_started: bool,
    pub last_command: Option<String>,
    pub changes: Option<String>,
    pub checks: Vec<ObservedCheck>,
    pub linked_workers: usize,
    pub duration_ns: Option<u64>,
    pub request_fact: Option<FactRef>,
    pub route: Option<ObservedRoute>,
    pub named_actions: Vec<ObservedNamedAction>,
}

impl CompletionBrief {
    /// True only when an exact source-linked passing check covers the exact
    /// reviewed artifact revision with complete coverage and no unresolved
    /// contradiction or conflicting claim. It still means retained recorded
    /// evidence, never the present checkout or a release.
    pub(crate) fn is_clean_recorded_pass(&self) -> bool {
        self.status == CompletionBriefStatus::RecordedRevisionPass
    }

    /// Explicitly always false: retained evidence never attests a current
    /// worktree, independent re-run or release state.
    pub(crate) fn current_worktree_verified(&self) -> bool {
        false
    }
}

/// Maximum plain Overview rows emitted for one exact brief: bounded observed
/// work plus an optional contextual action row.
pub(crate) const MAX_BRIEF_OVERVIEW_ROWS: usize = 8;
/// Retained for compatibility with callers that still bound check summaries.
pub(crate) const MAX_BRIEF_OVERVIEW_CHECKS: usize = 3;
/// Maximum exact technical references kept separately from plain rows.
pub(crate) const MAX_BRIEF_OVERVIEW_REFERENCES: usize = 14;

/// The five lead classes allowed on Overview. Exactly one is chosen from the
/// strongest recorded evidence: waiting, failed operation, current work,
/// stale checks, or outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefOverviewLeadKind {
    Waiting,
    FailedOperation,
    CurrentWork,
    StaleChecks,
    Outcome,
}

impl BriefOverviewLeadKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::FailedOperation => "Failed operation",
            Self::CurrentWork => "Current work",
            Self::StaleChecks => "Stale checks",
            Self::Outcome => "Outcome",
        }
    }
}

/// Kind of exact evidence the selected lead points at. UX32-04 maps this
/// typed target to the selected incident, request, change or recorded outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefTargetKind {
    Incident,
    Request,
    Operation,
    Check,
    Change,
    Outcome,
}

impl BriefTargetKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::Request => "request",
            Self::Operation => "operation",
            Self::Check => "check",
            Self::Change => "change",
            Self::Outcome => "outcome",
        }
    }
}

/// Exact, scoped target for the selected lead. These fields mirror the typed
/// incident target supplied by the incidents projection so the primary action
/// can open the exact evidence without re-resolving display text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefTarget {
    pub kind: BriefTargetKind,
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub observed_at_unix_ns: Option<u64>,
    pub occurrence: Option<u32>,
    pub operation_label: Option<String>,
    pub cause_label: Option<String>,
}

impl BriefTarget {
    /// Exact target is usable only at the same recorded snapshot.
    pub(crate) fn matches_snapshot(&self, snapshot: ReadSnapshot) -> bool {
        self.snapshot_id == Some(snapshot)
    }
}

/// One selected concern with its strongest supported next action and exact
/// target identity. Plain concern/action text never contains raw identifiers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefLead {
    pub kind: BriefOverviewLeadKind,
    pub concern: String,
    pub next_action: String,
    pub operation: Option<String>,
    pub cause: Option<String>,
    pub target: Option<BriefTarget>,
}

/// Why a lead has no usable contextual action. Stale/mismatched snapshots and
/// missing/unknown targets stay on Overview instead of redirecting elsewhere.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefActionBlock {
    StaleSnapshot,
    UnknownTarget,
    MissingTarget,
}

impl BriefActionBlock {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::StaleSnapshot => "stale snapshot",
            Self::UnknownTarget => "unknown target",
            Self::MissingTarget => "missing target",
        }
    }
}

/// How the destination must stay local: metadata-only local navigation, a
/// private request/edit that avoids private payload reveal, or a denied result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BriefActionLocality {
    LocalMetadata,
    PrivateLocal,
    DeniedLocal,
}

/// One contextual action bound to an exact target. The key is the shared
/// displayed key wired by the host; no action exists without a usable target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefAction {
    pub key: &'static str,
    pub label: &'static str,
    pub lead: BriefOverviewLeadKind,
    pub target: BriefTarget,
    pub locality: BriefActionLocality,
    pub local_reason: Option<&'static str>,
}

impl BriefAction {
    pub(crate) const KEY: &'static str = "Enter";
    pub(crate) const LABEL: &'static str = "Open exact evidence";

    pub(crate) fn row_value(&self) -> String {
        format!("{} · {}", self.key, self.label)
    }
}

/// Bounded Overview presentation: one concern row, one next-action row, an
/// optional contextual action row, and scoped technical references.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BriefOverview {
    pub lead: BriefLead,
    pub rows: Vec<MetricRow>,
    pub action: Option<BriefAction>,
    pub action_block: Option<BriefActionBlock>,
    pub references: Vec<MetricRow>,
}

fn overview_metric(label: &str, value: impl Into<String>) -> MetricRow {
    MetricRow {
        label: label.to_owned(),
        value: value.into(),
    }
}

fn push_unique_row(rows: &mut Vec<MetricRow>, seen: &mut Vec<String>, label: &str, value: String) {
    let value = clean_text(&value).trim().to_owned();
    if value.is_empty()
        || seen
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&value))
    {
        return;
    }
    seen.push(value.clone());
    rows.push(overview_metric(label, value));
}

fn fallback_observed_checks(verification: &VerificationSummary) -> Vec<ObservedCheck> {
    let mut latest: BTreeMap<&str, CheckResult> = BTreeMap::new();
    for check in &verification.checks {
        latest.insert(check.category.as_str(), check.result);
    }
    latest
        .into_iter()
        .map(|(category, result)| ObservedCheck {
            name: format!("{category} check"),
            operation: None,
            result,
            stale: verification.status == VerificationStatus::Stale
                && result == CheckResult::Passed,
            ordering_unknown: verification.status == VerificationStatus::Stale
                && result == CheckResult::Passed,
            event_id: String::new(),
            revision: 0,
            operation_id: None,
        })
        .collect()
}

fn reported_changes_text(changes: &ReportedChangesSummary) -> Option<String> {
    let mut parts = Vec::new();
    let present = |value: &SummaryValue<u64>| {
        matches!(value, SummaryValue::Known(_) | SummaryValue::Partial(_))
    };
    let count = |value: &SummaryValue<u64>| match value {
        SummaryValue::Known(value) => value.to_string(),
        SummaryValue::Partial(value) => format!("at least {value}"),
        _ => "unknown".into(),
    };
    if [
        &changes.added,
        &changes.updated,
        &changes.deleted,
        &changes.moved,
    ]
    .into_iter()
    .any(present)
    {
        parts.push(format!(
            "added {} · updated {} · deleted {} · moved {}",
            count(&changes.added),
            count(&changes.updated),
            count(&changes.deleted),
            count(&changes.moved)
        ));
    }
    if present(&changes.reported_targets) {
        let targets = count(&changes.reported_targets);
        let singular = matches!(
            &changes.reported_targets,
            SummaryValue::Known(1) | SummaryValue::Partial(1)
        );
        parts.push(format!("{targets} file{}", if singular { "" } else { "s" }));
    }
    if parts.is_empty() {
        if changes.records.iter().any(|record| {
            matches!(
                record.evidence,
                ChangeEvidence::ReportedEdit | ChangeEvidence::ReportedTarget
            )
        }) {
            Some("Edited files (reported)".into())
        } else {
            None
        }
    } else {
        Some(format!("Edited files · {} (reported)", parts.join(" · ")))
    }
}

fn summary_action_text(action: &ActionSummary) -> String {
    let result = match action.result {
        ActionResult::Started => "started",
        ActionResult::Succeeded => "succeeded",
        ActionResult::Passed => "passed",
        ActionResult::Failed => "failed",
        ActionResult::Interrupted => "interrupted",
        ActionResult::Completed => "completed",
        ActionResult::Recorded => "recorded",
        ActionResult::Denied => "denied",
        ActionResult::Unknown => "result unknown",
    };
    let label = clean_text(&action.label);
    let lower = label.to_ascii_lowercase();
    if lower.ends_with("reported")
        || lower.ends_with("requested")
        || lower.ends_with("recorded")
        || lower.ends_with("completed")
        || lower.ends_with("failed")
        || label.is_empty()
    {
        label
    } else {
        format!("{label} {result}")
    }
}

fn duration_label(nanos: u64, ongoing: bool) -> String {
    let seconds = nanos / 1_000_000_000;
    let base = if seconds < 60 {
        if seconds == 0 {
            "<1s".to_owned()
        } else {
            format!("{seconds}s")
        }
    } else if seconds < 3_600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3_600, (seconds % 3_600) / 60)
    };
    if ongoing {
        format!("{base} so far")
    } else {
        base
    }
}

fn reported_usage_text(usage: &UsageSummary) -> Option<String> {
    let token_value = |total: &agenturm_kernel::work_summary::SummaryTotal| match &total.value {
        SummaryValue::Known(value) => Some((*value, false)),
        SummaryValue::Partial(value) => Some((*value, true)),
        _ => None,
    };
    if let Some((total, partial)) = token_value(&usage.total_tokens) {
        return Some(if partial {
            format!("at least {total} tokens")
        } else {
            format!("{total} tokens")
        });
    }
    let input = token_value(&usage.input_tokens);
    let output = token_value(&usage.output_tokens);
    if input.is_some() || output.is_some() {
        let mut parts = Vec::new();
        if let Some((value, partial)) = input {
            parts.push(format!(
                "input {}{}",
                if partial { "at least " } else { "" },
                value
            ));
        }
        if let Some((value, partial)) = output {
            parts.push(format!(
                "output {}{}",
                if partial { "at least " } else { "" },
                value
            ));
        }
        parts.push("tokens".into());
        return Some(parts.join(" · "));
    }
    let cache_read = token_value(&usage.cache_read_tokens);
    let cache_write = token_value(&usage.cache_write_tokens);
    if cache_read.is_some() || cache_write.is_some() {
        let mut parts = Vec::new();
        if let Some((value, _)) = cache_read {
            parts.push(format!("cache read {value}"));
        }
        if let Some((value, _)) = cache_write {
            parts.push(format!("cache write {value}"));
        }
        parts.push("tokens".into());
        return Some(parts.join(" · "));
    }
    None
}

fn fact_reference_line(fact: &FactRef) -> String {
    let snapshot = fact
        .snapshot_id
        .map(|snapshot| snapshot.to_string())
        .unwrap_or_else(|| "unknown".into());
    format!(
        "{} · {} · revision {} · snapshot {}",
        fact.source_id.as_str(),
        fact.event_id,
        fact.revision,
        snapshot
    )
}

#[allow(clippy::too_many_arguments)]
fn lead_target(
    scope: &OutcomeScopeKey,
    kind: BriefTargetKind,
    fact: &FactRef,
    operation_id: Option<String>,
    occurrence: Option<u32>,
    operation_label: Option<String>,
    cause_label: Option<String>,
) -> BriefTarget {
    BriefTarget {
        kind,
        source_id: fact.source_id.as_str().to_owned(),
        session_id: fact
            .session_id
            .clone()
            .unwrap_or_else(|| scope.session_id.clone()),
        worker_id: fact.worker_id.clone(),
        turn_id: fact.turn_id.clone(),
        operation_id: operation_id.or_else(|| fact.operation_id.clone()),
        event_id: fact.event_id.clone(),
        revision: fact.revision,
        snapshot_id: fact.snapshot_id,
        observed_at_unix_ns: fact.observed_at_unix_ns,
        occurrence,
        operation_label,
        cause_label,
    }
}

fn incident_target_from_page(
    scope: &OutcomeScopeKey,
    target: &IncidentTarget,
    occurrence: u32,
) -> BriefTarget {
    BriefTarget {
        kind: BriefTargetKind::Incident,
        source_id: target.source_id.as_str().to_owned(),
        session_id: target.session_id.clone(),
        worker_id: target.worker_id.clone(),
        turn_id: target.turn_id.clone(),
        operation_id: target.operation_id.clone(),
        event_id: target.event_id.clone(),
        revision: target.revision,
        snapshot_id: target.snapshot_id,
        observed_at_unix_ns: target.observed_at_unix_ns,
        occurrence: Some(occurrence.max(1)),
        operation_label: (!target.operation_label.is_empty()
            && !target.operation_label.eq_ignore_ascii_case("Tool"))
        .then(|| clean_label(&target.operation_label)),
        cause_label: target.cause_label.as_deref().map(clean_label),
    }
    .with_scope_fallback(scope)
}

impl BriefTarget {
    fn with_scope_fallback(mut self, scope: &OutcomeScopeKey) -> Self {
        if self.session_id.is_empty() {
            self.session_id = scope.session_id.clone();
        }
        self
    }
}

fn fact_matches_target(fact: &FactRef, target: &BriefTarget) -> bool {
    fact.source_id.as_str() == target.source_id
        && fact.event_id == target.event_id
        && fact.revision == target.revision
}

fn latest_lead_check(
    checks: &[BriefCheck],
    matches: impl Fn(&BriefCheck) -> bool,
) -> Option<&BriefCheck> {
    checks
        .iter()
        .filter(|check| check.latest && matches(check))
        .max_by(|left, right| {
            (
                left.observed_at_unix_ns.unwrap_or(0),
                left.category.as_str(),
                left.fact.event_id.as_str(),
            )
                .cmp(&(
                    right.observed_at_unix_ns.unwrap_or(0),
                    right.category.as_str(),
                    right.fact.event_id.as_str(),
                ))
        })
}

impl CompletionBrief {
    /// Select one lead and its strongest supported next action from retained
    /// evidence. Missing facts are omitted instead of rendered as filler.
    pub(crate) fn overview(&self) -> BriefOverview {
        self.overview_for(None)
    }

    /// Same selection with the projected work summary available so waiting
    /// requests and current operations join the same five lead classes.
    /// Always builds a bounded observed-work projection; completed no-check
    /// reviews and research still show meaningful recorded activity.
    pub(crate) fn overview_for(&self, work: Option<&WorkSummary>) -> BriefOverview {
        let lead = self.select_overview_lead(work);
        let (action, action_block) = self.overview_action(&lead);
        let mut rows = self.observed_overview_rows(work, &lead);
        if let Some(action) = &action {
            if rows.len() >= MAX_BRIEF_OVERVIEW_ROWS {
                rows.truncate(MAX_BRIEF_OVERVIEW_ROWS - 1);
            }
            rows.push(overview_metric("Action", action.row_value()));
        } else {
            rows.truncate(MAX_BRIEF_OVERVIEW_ROWS);
        }
        let references = self.overview_reference_rows(&lead);
        BriefOverview {
            lead,
            rows,
            action,
            action_block,
            references,
        }
    }

    fn observed_overview_rows(
        &self,
        work: Option<&WorkSummary>,
        lead: &BriefLead,
    ) -> Vec<MetricRow> {
        let mut rows: Vec<MetricRow> = Vec::new();
        let mut seen_values: Vec<String> = Vec::new();
        let outcome_state = work
            .and_then(|work| work.outcome.known().map(|outcome| outcome.state))
            .or(self.lifecycle.state);

        let render_lead = match lead.kind {
            BriefOverviewLeadKind::Waiting
            | BriefOverviewLeadKind::FailedOperation
            | BriefOverviewLeadKind::CurrentWork
            | BriefOverviewLeadKind::StaleChecks => true,
            BriefOverviewLeadKind::Outcome => {
                matches!(
                    outcome_state,
                    Some(OutcomeState::Failed | OutcomeState::Interrupted)
                ) || lead.concern.starts_with("Failed")
                    || lead.concern.starts_with("Interrupted")
            }
        };
        if render_lead {
            push_unique_row(
                &mut rows,
                &mut seen_values,
                lead.kind.label(),
                clean_text(&lead.concern),
            );
        }

        // Observed checks: latest per category, named where evidence supplies a
        // safe operation label, with stale/unknown ordering kept visible.
        let mut observed_checks = self.observed.checks.clone();
        if observed_checks.is_empty()
            && let Some(verification) = work.and_then(|work| work.verification.known())
        {
            observed_checks = fallback_observed_checks(verification);
        }
        let check_suppressed_by_lead = |check: &ObservedCheck| match lead.kind {
            BriefOverviewLeadKind::StaleChecks => check.stale || check.ordering_unknown,
            BriefOverviewLeadKind::FailedOperation => {
                check.result == CheckResult::Failed
                    && lead.target.as_ref().is_some_and(|target| {
                        (check.event_id == target.event_id && check.revision == target.revision)
                            || (check.operation_id.is_some()
                                && check.operation_id == target.operation_id)
                    })
            }
            _ => false,
        };
        let all_check_texts: Vec<String> =
            observed_checks.iter().map(ObservedCheck::text).collect();
        let mut remaining_checks: Vec<&ObservedCheck> = observed_checks
            .iter()
            .filter(|check| !check_suppressed_by_lead(check))
            .collect();
        remaining_checks.sort_by_key(|check| {
            (
                !(check.result == CheckResult::Failed
                    || check.result == CheckResult::Unknown
                    || check.stale
                    || check.ordering_unknown),
                check.event_id.as_str(),
                check.revision,
            )
        });
        let checks_value = (!remaining_checks.is_empty()).then(|| {
            remaining_checks
                .iter()
                .take(3)
                .map(|check| check.text())
                .collect::<Vec<_>>()
                .join(" · ")
        });

        let changes_value = self.observed.changes.clone().or_else(|| {
            work.and_then(|work| work.reported_changes.known())
                .and_then(reported_changes_text)
        });
        let latest_action_entry =
            work.and_then(|work| work.latest_action.known())
                .filter(|action| {
                    !matches!(
                        action.kind,
                        WorkActionKind::Lifecycle
                            | WorkActionKind::Session
                            | WorkActionKind::UserRequest
                            | WorkActionKind::Permission
                    )
                });
        let last_action_value = self
            .observed
            .last_action
            .clone()
            .or_else(|| latest_action_entry.map(summary_action_text));
        let last_command_value = self.observed.last_command.clone();

        if let Some(checks) = &checks_value {
            push_unique_row(&mut rows, &mut seen_values, "Checks", checks.clone());
        }
        if let Some(changes) = &changes_value {
            push_unique_row(&mut rows, &mut seen_values, "Changes", changes.clone());
        }

        let represented = |text: &str, rows: &mut Vec<MetricRow>, seen: &mut Vec<String>| {
            let lower = text.to_ascii_lowercase();
            let in_seen = seen
                .iter()
                .any(|value| value.to_ascii_lowercase().contains(&lower));
            let in_lead = render_lead
                && lead
                    .concern
                    .to_ascii_lowercase()
                    .contains(lower.trim_end_matches('.'));
            let in_checks = all_check_texts
                .iter()
                .any(|check| check.to_ascii_lowercase() == lower);
            let in_existing = rows.iter().any(|row| {
                row.value
                    .to_ascii_lowercase()
                    .contains(lower.trim_end_matches('.'))
            });
            in_seen || in_lead || in_checks || in_existing
        };
        if let Some(last_action) = &last_action_value
            && !represented(last_action, &mut rows, &mut seen_values)
        {
            push_unique_row(
                &mut rows,
                &mut seen_values,
                "Last action",
                last_action.clone(),
            );
        }
        if let Some(command) = &last_command_value
            && last_action_value.as_deref() != Some(command.as_str())
            && !represented(command, &mut rows, &mut seen_values)
        {
            push_unique_row(&mut rows, &mut seen_values, "Last command", command.clone());
        }

        // Agent-claim row stays separate from observed checks and failures.
        match outcome_state {
            Some(OutcomeState::Completed)
                if !matches!(
                    lead.kind,
                    BriefOverviewLeadKind::Waiting | BriefOverviewLeadKind::CurrentWork
                ) =>
            {
                push_unique_row(
                    &mut rows,
                    &mut seen_values,
                    "Reported outcome",
                    "Completed".to_owned(),
                );
            }
            Some(OutcomeState::Failed | OutcomeState::Interrupted)
                if lead.kind != BriefOverviewLeadKind::Outcome =>
            {
                let label = if outcome_state == Some(OutcomeState::Failed) {
                    "Failed"
                } else {
                    "Interrupted"
                };
                push_unique_row(
                    &mut rows,
                    &mut seen_values,
                    "Reported outcome",
                    label.to_owned(),
                );
            }
            _ => {}
        }

        if let Some(duration_ns) = self.observed.duration_ns
            && duration_ns > 0
        {
            let ongoing = matches!(
                outcome_state,
                Some(OutcomeState::Running | OutcomeState::Paused)
            );
            let value = duration_label(duration_ns, ongoing);
            push_unique_row(&mut rows, &mut seen_values, "Duration", value);
        }
        if self.observed.linked_workers > 0 {
            let count = self.observed.linked_workers;
            let value = format!(
                "{count} child worker{} linked",
                if count == 1 { "" } else { "s" }
            );
            push_unique_row(&mut rows, &mut seen_values, "Linked workers", value);
        }
        if let Some(usage) = work.and_then(|work| work.usage.known())
            && let Some(value) = reported_usage_text(usage)
        {
            push_unique_row(&mut rows, &mut seen_values, "Reported usage", value);
        }

        let has_work_row = rows.iter().any(|row| {
            matches!(
                row.label.as_str(),
                "Checks" | "Changes" | "Last action" | "Last command"
            )
        });
        if self.observed.request_fact.is_some()
            && lead.kind != BriefOverviewLeadKind::Waiting
            && !has_work_row
        {
            push_unique_row(
                &mut rows,
                &mut seen_values,
                "Request",
                "Recorded".to_owned(),
            );
        }
        if rows.is_empty() {
            push_unique_row(
                &mut rows,
                &mut seen_values,
                "Activity",
                "No recorded activity for this session".to_owned(),
            );
        }
        rows
    }

    pub(crate) fn overview_rows(&self) -> Vec<MetricRow> {
        self.overview().rows
    }

    /// One contextual action exists only when the selected lead has an exact
    /// target at the current snapshot and exact scope. Stale/mismatched
    /// snapshots and missing/unknown targets stay local without an action.
    fn overview_action(&self, lead: &BriefLead) -> (Option<BriefAction>, Option<BriefActionBlock>) {
        let Some(target) = &lead.target else {
            return (None, Some(BriefActionBlock::MissingTarget));
        };
        match (target.snapshot_id, self.snapshot_id) {
            (Some(target_snapshot), Some(current_snapshot))
                if target_snapshot == current_snapshot => {}
            (Some(_), Some(_)) => return (None, Some(BriefActionBlock::StaleSnapshot)),
            _ => return (None, Some(BriefActionBlock::UnknownTarget)),
        }
        if target.source_id != self.scope.source_id.as_str()
            || target.session_id != self.scope.session_id
            || target.worker_id != self.scope.worker_id
        {
            return (None, Some(BriefActionBlock::UnknownTarget));
        }
        let denied = target
            .cause_label
            .as_deref()
            .is_some_and(|cause| cause.to_ascii_lowercase().contains("denied"))
            || self.incidents.iter().any(|incident| {
                incident
                    .target
                    .as_ref()
                    .is_some_and(|incident_target| incident_target == target)
                    && incident.local_only
            });
        let (locality, local_reason) = if denied {
            (
                BriefActionLocality::DeniedLocal,
                Some("denied result stays local"),
            )
        } else if matches!(
            target.kind,
            BriefTargetKind::Request | BriefTargetKind::Change
        ) {
            (
                BriefActionLocality::PrivateLocal,
                Some("private content stays local"),
            )
        } else {
            (BriefActionLocality::LocalMetadata, None)
        };
        (
            Some(BriefAction {
                key: BriefAction::KEY,
                label: BriefAction::LABEL,
                lead: lead.kind,
                target: target.clone(),
                locality,
                local_reason,
            }),
            None,
        )
    }

    fn select_overview_lead(&self, work: Option<&WorkSummary>) -> BriefLead {
        if let Some(work) = work
            && let Some(waiting) = priority::rank(work)
                .into_iter()
                .find(|lead| lead.kind == PriorityKind::PendingInput)
        {
            return BriefLead {
                kind: BriefOverviewLeadKind::Waiting,
                concern: clean_text(&waiting.row_value()),
                next_action: "Respond to the pending request.".into(),
                operation: None,
                cause: None,
                target: waiting.fact.as_ref().map(|fact| {
                    lead_target(
                        &self.scope,
                        BriefTargetKind::Request,
                        fact,
                        None,
                        Some(1),
                        None,
                        None,
                    )
                }),
            };
        }
        if let Some(lead) = self.failed_operation_lead() {
            return lead;
        }
        if let Some(lead) = self.failed_outcome_lead(work) {
            return lead;
        }
        if let Some(lead) = self.current_work_lead(work) {
            return lead;
        }
        if let Some(lead) = self.stale_checks_lead() {
            return lead;
        }
        self.outcome_lead()
    }

    fn observed_operation_name(
        &self,
        event_id: &str,
        revision: u32,
        operation_id: Option<&str>,
    ) -> Option<String> {
        if let Some(check) = self.observed.checks.iter().find(|check| {
            (check.event_id == event_id && check.revision == revision)
                || (operation_id.is_some() && check.operation_id.as_deref() == operation_id)
        }) && let Some(operation) = check
            .operation
            .as_deref()
            .map(str::trim)
            .filter(|operation| !operation.is_empty())
        {
            return Some(operation.to_owned());
        }
        self.observed
            .named_actions
            .iter()
            .find(|action| action.matches_fact(event_id, revision, operation_id))
            .and_then(|action| {
                action
                    .operation
                    .as_deref()
                    .map(str::trim)
                    .filter(|operation| !operation.is_empty())
                    .map(str::to_owned)
            })
    }

    fn outcome_route_target(&self, existing: Option<BriefTarget>) -> Option<BriefTarget> {
        if let Some(route) = &self.observed.route {
            return Some(lead_target(
                &self.scope,
                route.kind,
                &route.fact,
                route.fact.operation_id.clone(),
                Some(1),
                None,
                None,
            ));
        }
        if let Some(request) = &self.observed.request_fact {
            return Some(lead_target(
                &self.scope,
                BriefTargetKind::Request,
                request,
                None,
                Some(1),
                None,
                None,
            ));
        }
        existing
    }

    fn failed_operation_lead(&self) -> Option<BriefLead> {
        struct Candidate {
            operation: Option<String>,
            cause: Option<String>,
            target: BriefTarget,
            observed_at: u64,
            event_id: String,
        }
        let mut candidates = Vec::new();
        for incident in &self.incidents {
            if incident.state != IncidentState::Unresolved {
                continue;
            }
            let Some(target) = incident.target.clone() else {
                continue;
            };
            let observed_at = incident
                .observed_at_unix_ns
                .or(target.observed_at_unix_ns)
                .unwrap_or(0);
            candidates.push(Candidate {
                operation: known_operation_label(incident.operation.as_deref()),
                cause: incident.cause.clone(),
                event_id: target.event_id.clone(),
                target,
                observed_at,
            });
        }
        for check in &self.checks {
            if !(check.latest && check.result == CheckResult::Failed) {
                continue;
            }
            if candidates.iter().any(|candidate| {
                candidate.target.source_id == check.fact.source_id.as_str()
                    && candidate.target.event_id == check.fact.event_id
                    && candidate.target.revision == check.fact.revision
            }) {
                continue;
            }
            let category = clean_label(&check.category);
            let operation_label = (!category.is_empty()).then(|| format!("Check · {category}"));
            let observed_at = check
                .observed_at_unix_ns
                .or(check.fact.observed_at_unix_ns)
                .unwrap_or(0);
            let target = lead_target(
                &self.scope,
                BriefTargetKind::Check,
                &check.fact,
                check.fact.operation_id.clone(),
                Some(1),
                operation_label.clone(),
                None,
            );
            candidates.push(Candidate {
                operation: known_operation_label(operation_label.as_deref()),
                cause: None,
                event_id: target.event_id.clone(),
                target,
                observed_at,
            });
        }
        let candidate = candidates.into_iter().max_by(|left, right| {
            (
                left.observed_at,
                left.operation.is_some(),
                left.event_id.as_str(),
            )
                .cmp(&(
                    right.observed_at,
                    right.operation.is_some(),
                    right.event_id.as_str(),
                ))
        })?;
        let named_operation = self.observed_operation_name(
            &candidate.target.event_id,
            candidate.target.revision,
            candidate.target.operation_id.as_deref(),
        );
        let denied = candidate
            .cause
            .as_deref()
            .is_some_and(|cause| cause.to_ascii_lowercase().contains("denied"));
        let concern = if let Some(operation) = named_operation {
            if denied {
                format!("{operation} denied.")
            } else {
                format!("{operation} failed.")
            }
        } else {
            match (&candidate.operation, &candidate.cause) {
                (Some(operation), Some(cause)) => {
                    let noun = operation
                        .split('·')
                        .next()
                        .map(str::trim)
                        .filter(|noun| !noun.is_empty());
                    let states_operation = noun.is_some_and(|noun| {
                        cause
                            .to_ascii_lowercase()
                            .contains(&noun.to_ascii_lowercase())
                    });
                    if states_operation {
                        format!("{cause}. Recovery unknown.")
                    } else {
                        format!("{operation} failed: {cause}. Recovery unknown.")
                    }
                }
                (Some(operation), None) => {
                    format!("{operation} failed. Recovery unknown.")
                }
                (None, _) => "An earlier operation failed. Recovery unknown.".into(),
            }
        };
        Some(BriefLead {
            kind: BriefOverviewLeadKind::FailedOperation,
            concern,
            next_action: "Inspect the failed operation and its cause.".into(),
            operation: candidate.operation,
            cause: candidate.cause,
            target: Some(candidate.target),
        })
    }

    fn failed_outcome_lead(&self, work: Option<&WorkSummary>) -> Option<BriefLead> {
        let (state, fact, cause) = match self.lifecycle.state {
            Some(state @ (OutcomeState::Failed | OutcomeState::Interrupted)) => (
                state,
                self.lifecycle.fact.clone(),
                self.lifecycle.reason_code.clone(),
            ),
            _ => {
                let work = work?;
                let outcome = work.outcome.known()?;
                if !matches!(
                    outcome.state,
                    OutcomeState::Failed | OutcomeState::Interrupted
                ) {
                    return None;
                }
                (
                    outcome.state,
                    Some(outcome.fact.clone()),
                    outcome.reason_code.as_deref().and_then(safe_reason_code),
                )
            }
        };
        let (concern, next_action) = match state {
            OutcomeState::Failed => (
                "Failed · recorded agent outcome failed.",
                "Inspect the recorded failure and its cause.",
            ),
            OutcomeState::Interrupted => (
                "Interrupted · recorded agent outcome interrupted.",
                "Review the interrupted run before relying on completion.",
            ),
            _ => return None,
        };
        Some(BriefLead {
            kind: BriefOverviewLeadKind::Outcome,
            concern: concern.into(),
            next_action: next_action.into(),
            operation: None,
            cause: cause.clone(),
            target: fact.map(|fact| {
                lead_target(
                    &self.scope,
                    BriefTargetKind::Outcome,
                    &fact,
                    None,
                    Some(1),
                    None,
                    cause,
                )
            }),
        })
    }

    fn current_work_lead(&self, work: Option<&WorkSummary>) -> Option<BriefLead> {
        if let Some(work) = work
            && let Some(active) = priority::rank(work)
                .into_iter()
                .find(|lead| lead.kind == PriorityKind::ActiveOperation)
        {
            let concern = if self.observed.last_action_started
                && let Some(last_action) = &self.observed.last_action
            {
                let impact = match work.outcome.known().map(|outcome| outcome.state) {
                    Some(OutcomeState::Paused) => "run is paused",
                    Some(OutcomeState::Running) => "run is active",
                    _ => "no result recorded in this scope",
                };
                format!("{last_action} · {impact}")
            } else {
                clean_text(&active.row_value())
            };
            return Some(BriefLead {
                kind: BriefOverviewLeadKind::CurrentWork,
                concern,
                next_action: "Wait for the active operation to finish or inspect it in Activity."
                    .into(),
                operation: None,
                cause: None,
                target: active.fact.as_ref().map(|fact| {
                    lead_target(
                        &self.scope,
                        BriefTargetKind::Operation,
                        fact,
                        None,
                        Some(1),
                        None,
                        None,
                    )
                }),
            });
        }
        let outcome_state = self
            .lifecycle
            .state
            .or_else(|| work.and_then(|work| work.outcome.known().map(|outcome| outcome.state)));
        let outcome_fact = self.lifecycle.fact.clone().or_else(|| {
            work.and_then(|work| work.outcome.known().map(|outcome| outcome.fact.clone()))
        });
        let named_active = self
            .observed
            .last_action_started
            .then(|| self.observed.last_action.clone())
            .flatten();
        let outcome_target = |fact: Option<FactRef>| {
            self.outcome_route_target(fact.map(|fact| {
                lead_target(
                    &self.scope,
                    BriefTargetKind::Outcome,
                    &fact,
                    None,
                    Some(1),
                    None,
                    None,
                )
            }))
        };
        match outcome_state {
            Some(OutcomeState::Running) => Some(BriefLead {
                kind: BriefOverviewLeadKind::CurrentWork,
                concern: named_active.map_or_else(
                    || "Running · no current operation recorded.".into(),
                    |action| format!("{action} · run is active"),
                ),
                next_action: "Wait for the run to finish or follow it in Activity.".into(),
                operation: None,
                cause: None,
                target: outcome_target(outcome_fact),
            }),
            Some(OutcomeState::Paused) => Some(BriefLead {
                kind: BriefOverviewLeadKind::CurrentWork,
                concern: named_active.map_or_else(
                    || "Paused · no current operation recorded.".into(),
                    |action| format!("{action} · run is paused"),
                ),
                next_action: "Inspect the paused run before continuing.".into(),
                operation: None,
                cause: None,
                target: outcome_target(outcome_fact),
            }),
            _ => None,
        }
    }

    fn stale_checks_lead(&self) -> Option<BriefLead> {
        let stale_check = latest_lead_check(&self.checks, |check| {
            check.stale || check.chronology == DecisionCheckChronology::LaterReportedEdit
        });
        let ordering_check = latest_lead_check(&self.checks, |check| {
            check.ordering_unknown || check.chronology == DecisionCheckChronology::UnknownOrdering
        });
        let change_after_pass = self.latest_change.as_ref().filter(|change| {
            matches!(
                change.relation,
                BriefChangeRelation::AfterPassingCheck { .. }
                    | BriefChangeRelation::ArtifactDiffersFromPassingCheck { .. }
            )
        });
        let change_after_pass_category =
            change_after_pass.and_then(|change| match &change.relation {
                BriefChangeRelation::AfterPassingCheck { check_category }
                | BriefChangeRelation::ArtifactDiffersFromPassingCheck { check_category } => {
                    check_category.clone()
                }
                _ => None,
            });
        let stale = self.status == CompletionBriefStatus::LaterChangeWarning
            || change_after_pass.is_some()
            || stale_check.is_some()
            || self.receipt.unmatched_later_change_warning.is_some()
            || self.conflicts.iter().any(|conflict| {
                matches!(
                    conflict.kind,
                    BriefConflictKind::StaleCheck | BriefConflictKind::LaterChangeAfterPass
                )
            });
        let ordering = self.status == CompletionBriefStatus::UnknownOrdering
            || ordering_check.is_some()
            || self
                .latest_change
                .as_ref()
                .is_some_and(|change| change.relation == BriefChangeRelation::OrderingUnknown)
            || self
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::MissingOrdering);
        if !stale && !ordering {
            return None;
        }
        let category = stale_check
            .map(|check| clean_label(&check.category))
            .filter(|category| !category.is_empty())
            .or_else(|| {
                change_after_pass_category
                    .map(|category| clean_label(&category))
                    .filter(|category| !category.is_empty())
            })
            .or_else(|| {
                ordering_check
                    .map(|check| clean_label(&check.category))
                    .filter(|category| !category.is_empty())
            });
        let named_operation = stale_check.or(ordering_check).and_then(|check| {
            self.observed_operation_name(
                &check.fact.event_id,
                check.fact.revision,
                check.fact.operation_id.as_deref(),
            )
        });
        let concern = if stale {
            match (&named_operation, &category) {
                (Some(operation), _) => format!(
                    "{operation} passed before a later recorded change; the pass does not cover it."
                ),
                (None, Some(category)) => format!(
                    "Check '{category}' passed before a later recorded change; the pass does not cover it."
                ),
                (None, None) => {
                    "A recorded check passed before a later recorded change; the pass does not cover it."
                        .into()
                }
            }
        } else {
            match (&named_operation, &category) {
                (Some(operation), _) => format!(
                    "{operation} and a recorded change cannot be ordered; the pass is not established."
                ),
                (None, Some(category)) => format!(
                    "Check '{category}' and a recorded change cannot be ordered; the pass is not established."
                ),
                (None, None) => {
                    "A recorded check and a later change cannot be ordered; the pass is not established."
                        .into()
                }
            }
        };
        let next_action = match (&category, stale) {
            (Some(category), true) => {
                format!("Re-run check '{category}' after the latest change.")
            }
            (Some(category), false) => {
                format!(
                    "Record distinct times, then re-run check '{category}' after the latest change."
                )
            }
            (None, true) => "Re-run the check after the latest change.".into(),
            (None, false) => {
                "Record distinct times, then re-run the check after the latest change.".into()
            }
        };
        let target = if let Some(change) = change_after_pass {
            Some(lead_target(
                &self.scope,
                BriefTargetKind::Change,
                &change.fact,
                None,
                Some(1),
                None,
                None,
            ))
        } else if let Some(check) = stale_check.or(ordering_check) {
            Some(lead_target(
                &self.scope,
                BriefTargetKind::Check,
                &check.fact,
                check.fact.operation_id.clone(),
                Some(1),
                None,
                None,
            ))
        } else {
            self.latest_change.as_ref().map(|change| {
                lead_target(
                    &self.scope,
                    BriefTargetKind::Change,
                    &change.fact,
                    None,
                    Some(1),
                    None,
                    None,
                )
            })
        };
        Some(BriefLead {
            kind: BriefOverviewLeadKind::StaleChecks,
            concern,
            next_action,
            operation: None,
            cause: None,
            target,
        })
    }

    fn outcome_lead(&self) -> BriefLead {
        if self.lifecycle.state == Some(OutcomeState::Completed) {
            return self.completed_outcome_lead();
        }
        self.missing_outcome_lead()
    }

    fn completed_outcome_lead(&self) -> BriefLead {
        let lifecycle_target = self.lifecycle.fact.as_ref().map(|fact| {
            lead_target(
                &self.scope,
                BriefTargetKind::Outcome,
                fact,
                fact.operation_id.clone(),
                Some(1),
                None,
                None,
            )
        });
        BriefLead {
            kind: BriefOverviewLeadKind::Outcome,
            concern: "Completed".into(),
            next_action: String::new(),
            operation: None,
            cause: None,
            target: self.outcome_route_target(lifecycle_target),
        }
    }

    fn missing_outcome_lead(&self) -> BriefLead {
        let existing = if self.status == CompletionBriefStatus::RecordedRevisionPass {
            self.reviewed_artifact.exact.as_ref().map(|artifact| {
                lead_target(
                    &self.scope,
                    BriefTargetKind::Check,
                    &artifact.fact,
                    artifact.fact.operation_id.clone(),
                    Some(1),
                    None,
                    None,
                )
            })
        } else if self.lifecycle.state == Some(OutcomeState::Unknown) {
            self.lifecycle.fact.as_ref().map(|fact| {
                lead_target(
                    &self.scope,
                    BriefTargetKind::Outcome,
                    fact,
                    None,
                    Some(1),
                    None,
                    None,
                )
            })
        } else if let Some(check) =
            latest_lead_check(&self.checks, |check| check.result == CheckResult::Failed)
        {
            Some(lead_target(
                &self.scope,
                BriefTargetKind::Check,
                &check.fact,
                check.fact.operation_id.clone(),
                Some(1),
                None,
                None,
            ))
        } else {
            self.lifecycle
                .fact
                .as_ref()
                .map(|fact| {
                    lead_target(
                        &self.scope,
                        BriefTargetKind::Outcome,
                        fact,
                        None,
                        Some(1),
                        None,
                        None,
                    )
                })
                .or_else(|| {
                    self.latest_change.as_ref().map(|change| {
                        lead_target(
                            &self.scope,
                            BriefTargetKind::Change,
                            &change.fact,
                            None,
                            Some(1),
                            None,
                            None,
                        )
                    })
                })
        };
        BriefLead {
            kind: BriefOverviewLeadKind::Outcome,
            concern: if self.lifecycle.state == Some(OutcomeState::Unknown) {
                "Outcome unknown".into()
            } else {
                "Outcome not recorded".into()
            },
            next_action: String::new(),
            operation: None,
            cause: None,
            target: self.outcome_route_target(existing),
        }
    }

    fn overview_reference_rows(&self, lead: &BriefLead) -> Vec<MetricRow> {
        let mut references = Vec::new();
        let mut push = |label: &str, value: String| {
            if references.len() < MAX_BRIEF_OVERVIEW_REFERENCES {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    references.push(overview_metric(label, trimmed));
                }
            }
        };
        push("Lead", lead.kind.label().to_owned());
        push("Source", self.scope.source_id.as_str().to_owned());
        push("Session", self.scope.session_id.clone());
        if let Some(worker) = &self.scope.worker_id {
            push("Worker", worker.clone());
        }
        if let Some(turn) = &self.scope.turn_id {
            push("Turn", turn.clone());
        }
        if let Some(operation) = &lead.operation {
            push("Operation", operation.clone());
        }
        if let Some(cause) = &lead.cause {
            push("Cause", cause.clone());
        }
        if let Some(target) = &lead.target {
            push("Target", target.kind.label().to_owned());
            if let Some(operation_id) = &target.operation_id {
                push("Operation id", operation_id.clone());
            }
            push("Event", target.event_id.clone());
            push("Revision", target.revision.to_string());
            if let Some(snapshot) = target.snapshot_id {
                push("Snapshot", snapshot.to_string());
            }
            if let Some(occurrence) = target.occurrence {
                push("Occurrence", occurrence.to_string());
            }
        }
        if let Some(fact) = &self.lifecycle.fact {
            push("Outcome", fact_reference_line(fact));
        }
        match lead.kind {
            BriefOverviewLeadKind::FailedOperation => {
                if let Some(target) = &lead.target {
                    if let Some(incident) = self
                        .incidents
                        .iter()
                        .find(|incident| fact_matches_target(&incident.original_fact, target))
                    {
                        for evidence in incident.evidence.iter().take(4) {
                            push("Evidence", fact_reference_line(&evidence.fact));
                        }
                    } else if let Some(check) = self
                        .checks
                        .iter()
                        .find(|check| fact_matches_target(&check.fact, target))
                    {
                        let category = clean_label(&check.category);
                        let line = if category.is_empty() {
                            fact_reference_line(&check.fact)
                        } else {
                            format!("{category} · {}", fact_reference_line(&check.fact))
                        };
                        push("Check", line);
                    }
                }
            }
            BriefOverviewLeadKind::StaleChecks => {
                for check in self
                    .checks
                    .iter()
                    .filter(|check| {
                        check.latest
                            && (check.stale
                                || check.chronology == DecisionCheckChronology::LaterReportedEdit
                                || check.ordering_unknown
                                || check.chronology == DecisionCheckChronology::UnknownOrdering)
                    })
                    .take(3)
                {
                    let category = clean_label(&check.category);
                    let line = if category.is_empty() {
                        fact_reference_line(&check.fact)
                    } else {
                        format!("{category} · {}", fact_reference_line(&check.fact))
                    };
                    push("Check", line);
                }
                if let Some(change) = &self.latest_change {
                    push(
                        "Change",
                        format!(
                            "{} · {}",
                            change.kind.label(),
                            fact_reference_line(&change.fact)
                        ),
                    );
                }
            }
            BriefOverviewLeadKind::Outcome => {
                if let Some(artifact) = &self.reviewed_artifact.exact {
                    push(
                        "Reviewed artifact",
                        format!(
                            "{} · {}",
                            artifact.artifact_kind,
                            fact_reference_line(&artifact.fact)
                        ),
                    );
                }
                for check in self.checks.iter().filter(|check| check.latest).take(4) {
                    let category = clean_label(&check.category);
                    let line = if category.is_empty() {
                        fact_reference_line(&check.fact)
                    } else {
                        format!("{category} · {}", fact_reference_line(&check.fact))
                    };
                    push("Check", line);
                }
            }
            BriefOverviewLeadKind::Waiting | BriefOverviewLeadKind::CurrentWork => {}
        }
        references
    }
}

struct ReceiptView<'a> {
    available: bool,
    owner_matched: bool,
    matched_scope: bool,
    verdict: Option<&'static str>,
    next_human_action: Option<&'a str>,
    selected_artifact: Option<&'a ArtifactPresentation>,
    sequence: &'a [RecordedSequenceEntry],
    historical: bool,
    page_truncated: bool,
    coverage_complete: Option<bool>,
    unresolved_links: usize,
    unattached_artifact_revisions: usize,
    unattached_links: usize,
}

impl<'a> ReceiptView<'a> {
    fn empty() -> Self {
        Self {
            available: false,
            owner_matched: false,
            matched_scope: false,
            verdict: None,
            next_human_action: None,
            selected_artifact: None,
            sequence: &[],
            historical: false,
            page_truncated: false,
            coverage_complete: None,
            unresolved_links: 0,
            unattached_artifact_revisions: 0,
            unattached_links: 0,
        }
    }

    fn from_presentation(
        presentation: &'a ReceiptRevisionPresentation,
        owner: &OutcomeScopeKey,
    ) -> Self {
        let owner_matched = scope_identity_matches(owner, &presentation.owner);
        let matched_scope = presentation
            .scopes
            .iter()
            .find(|scope| scope_identity_matches(owner, &scope.scope));
        let verdict = matched_scope.map(|scope| scope.verdict).or_else(|| {
            (owner_matched && presentation.exact_turn)
                .then(|| presentation.primary_verdict())
                .flatten()
        });
        Self {
            available: true,
            owner_matched,
            matched_scope: matched_scope.is_some(),
            verdict,
            next_human_action: matched_scope
                .map(|scope| scope.next_human_action)
                .or_else(|| owner_matched.then_some(presentation.next_human_action)),
            selected_artifact: matched_scope.and_then(|scope| scope.selected_artifact.as_ref()),
            sequence: if owner_matched {
                presentation.recorded_sequence.as_slice()
            } else {
                &[]
            },
            historical: owner_matched && presentation.historical,
            page_truncated: owner_matched && presentation.page_truncated,
            coverage_complete: matched_scope.map(|scope| scope.coverage.complete),
            unresolved_links: if owner_matched {
                presentation.unresolved_links
            } else {
                0
            },
            unattached_artifact_revisions: if owner_matched {
                presentation.unattached_artifact_revisions
            } else {
                0
            },
            unattached_links: if owner_matched {
                presentation.unattached_links
            } else {
                0
            },
        }
    }

    fn from_scope(scope: &'a RevisionScopePresentation, owner: &OutcomeScopeKey) -> Self {
        let owner_matched = scope_identity_matches(owner, &scope.scope);
        Self {
            available: true,
            owner_matched,
            matched_scope: owner_matched,
            verdict: owner_matched.then_some(scope.verdict),
            next_human_action: owner_matched.then_some(scope.next_human_action),
            selected_artifact: owner_matched
                .then_some(scope.selected_artifact.as_ref())
                .flatten(),
            sequence: &[],
            historical: false,
            page_truncated: false,
            coverage_complete: owner_matched.then_some(scope.coverage.complete),
            unresolved_links: 0,
            unattached_artifact_revisions: 0,
            unattached_links: 0,
        }
    }
}

fn scope_identity_matches(owner: &OutcomeScopeKey, identity: &ScopeIdentity) -> bool {
    identity.source_id == owner.source_id.as_str()
        && identity.session_id == owner.session_id
        && identity.worker_id.as_deref() == owner.worker_id.as_deref()
        && identity.turn_id.as_deref() == owner.turn_id.as_deref()
}

/// Combine already-reduced kernel facts and the existing review receipt into
/// one evidence-backed completion brief for `owner`.
pub(crate) fn project_completion_brief(
    owner: &OutcomeScopeKey,
    verdicts: &DecisionVerdictReduction,
    incidents: &DecisionIncidentReduction,
    revision_reduction: &RevisionVerificationReduction,
    receipt: Option<&ReceiptRevisionPresentation>,
    page_truncated: bool,
) -> CompletionBrief {
    let receipt_view = receipt.map_or_else(ReceiptView::empty, |receipt| {
        ReceiptView::from_presentation(receipt, owner)
    });
    build_completion_brief(
        owner,
        verdicts,
        incidents,
        revision_reduction,
        receipt_view,
        page_truncated,
        None,
    )
}

/// Same as [`project_completion_brief`] but consumes the per-scope review
/// receipt presentation returned by the turn-review projection.
pub(crate) fn project_completion_brief_with_scope(
    owner: &OutcomeScopeKey,
    verdicts: &DecisionVerdictReduction,
    incidents: &DecisionIncidentReduction,
    revision_reduction: &RevisionVerificationReduction,
    receipt_scope: Option<&RevisionScopePresentation>,
    page_truncated: bool,
) -> CompletionBrief {
    let receipt_view = receipt_scope.map_or_else(ReceiptView::empty, |scope| {
        ReceiptView::from_scope(scope, owner)
    });
    build_completion_brief(
        owner,
        verdicts,
        incidents,
        revision_reduction,
        receipt_view,
        page_truncated,
        None,
    )
}

/// Observation convenience entrypoint: reduces the admitted observations
/// through the shared kernel reducers and projects the brief for `owner`.
pub(crate) fn reduce_completion_brief(
    evidence: &[Observation],
    summaries: &[WorkSummary],
    capture: &[CaptureCoverage],
    owner: &OutcomeScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    receipt: Option<&ReceiptRevisionPresentation>,
    page_truncated: bool,
) -> CompletionBrief {
    let verdicts =
        reduce_decision_verdicts(evidence, summaries, capture, snapshot_id, page_truncated);
    let refs: Vec<&Observation> = evidence.iter().collect();
    let page = incidents::group_incidents(&refs, snapshot_id, page_truncated);
    let incidents = DecisionIncidentReduction {
        snapshot_id: page.snapshot_id,
        page_truncated: page.page_truncated,
        incidents: page
            .incidents
            .iter()
            .map(|incident| incident.decision.clone())
            .collect(),
        unbound_signals: page.unbound_signals.clone(),
        coverage: page.coverage.clone(),
    };
    let revision_reduction = reduce_revision_verification(evidence, snapshot_id, page_truncated);
    let receipt_view = receipt.map_or_else(ReceiptView::empty, |receipt| {
        ReceiptView::from_presentation(receipt, owner)
    });
    let mut brief = build_completion_brief(
        owner,
        &verdicts,
        &incidents,
        &revision_reduction,
        receipt_view,
        page_truncated,
        Some(&page),
    );
    enrich_brief_from_evidence(&mut brief, &refs);
    brief.observed = project_observed_work(&brief, &refs, owner, snapshot_id, page_truncated);
    brief
}

/// Session Overview wiring helper: derive the exact owner scope matching the
/// latest confirmed turn for the session page (or the session's pinned scope
/// when no turn lifecycle is retained). Existing worker/turn filters stay
/// exact; no sibling worker or turn is included.
pub(crate) fn session_overview_owner(
    session: &agenturm_ui::RecordedSession,
    evidence: &[&Observation],
) -> Option<OutcomeScopeKey> {
    let source_id = ExtensionId::parse(session.harness_id.clone()).ok()?;
    let rows: Vec<&Observation> = evidence
        .iter()
        .copied()
        .filter(|row| {
            row.harness_id == source_id
                && row.identity.scope == ObservationScope::Session
                && row.identity.session_id.as_deref() == Some(session.session_id.as_str())
        })
        .collect();
    let lifecycles = reduce_turn_lifecycles(&rows, None, false);
    let selected = lifecycles
        .iter()
        .filter(|turn| {
            session
                .turn_id
                .as_deref()
                .is_none_or(|turn_id| turn.key.turn_id == turn_id)
                && session
                    .worker_id
                    .as_deref()
                    .is_none_or(|worker_id| turn.key.worker_id.as_deref() == Some(worker_id))
        })
        .max_by(|left, right| {
            (left.last_observed_at_unix_ns, &left.key)
                .cmp(&(right.last_observed_at_unix_ns, &right.key))
        });
    if let Some(turn) = selected {
        return Some(OutcomeScopeKey::from_turn_key(&turn.key));
    }
    // An unfinished turn may have message/tool facts without a terminal
    // lifecycle. Keep that exact turn as the observed-work scope instead of
    // dropping every turn-tagged row from Overview.
    let latest_turn = rows
        .iter()
        .filter(|row| {
            session
                .worker_id
                .as_deref()
                .is_none_or(|worker| row.identity.worker_id.as_deref() == Some(worker))
        })
        .filter_map(|row| {
            row.identity
                .turn_id
                .as_deref()
                .filter(|turn| !turn.is_empty())
                .map(|turn| (row.observed_at_unix_ns, turn))
        })
        .max()
        .map(|(_, turn)| turn.to_owned());
    Some(OutcomeScopeKey {
        source_id,
        session_id: session.session_id.clone(),
        worker_id: session.worker_id.clone(),
        turn_id: latest_turn.or_else(|| session.turn_id.clone()),
    })
}

/// Session Overview wiring helper: reduce one session-page brief while
/// preserving exact per-fact identity. A session row has no pinned turn, so
/// the brief anchors on the latest confirmed turn when present, includes
/// session-scoped facts that carry no turn (for example shell checks recorded
/// by a provider without a turn id), and excludes other turns/workers. The
/// view scope is normalized only for reduction; every `FactRef` is restored
/// to its exact original turn identity before returning.
pub(crate) fn project_session_overview_brief(
    evidence: &[&Observation],
    _work: &WorkSummary,
    owner: &OutcomeScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    receipt: Option<&ReceiptRevisionPresentation>,
    page_truncated: bool,
) -> CompletionBrief {
    let owner_worker = owner
        .worker_id
        .as_deref()
        .filter(|worker| !worker.is_empty());
    let owner_turn = owner.turn_id.as_deref().filter(|turn| !turn.is_empty());
    let mut original_turns: BTreeMap<(String, Option<String>, String, u32), Option<String>> =
        BTreeMap::new();
    let mut owned = Vec::new();
    for row in evidence {
        if row.harness_id != owner.source_id
            || row.identity.session_id.as_deref() != Some(owner.session_id.as_str())
            || row.identity.scope != ObservationScope::Session
        {
            continue;
        }
        let row_worker = row
            .identity
            .worker_id
            .as_deref()
            .filter(|worker| !worker.is_empty());
        if row_worker != owner_worker {
            continue;
        }
        let row_turn = row
            .identity
            .turn_id
            .as_deref()
            .filter(|turn| !turn.is_empty());
        if row_turn.is_some() && row_turn != owner_turn {
            continue;
        }
        if !matches!(
            row.kind,
            ObservationKind::Lifecycle { .. }
                | ObservationKind::Check { .. }
                | ObservationKind::FileEdit(_)
                | ObservationKind::FileChange(_)
                | ObservationKind::Diagnostic { .. }
                | ObservationKind::NativeRequest(_)
                | ObservationKind::PermissionDecision(_)
                | ObservationKind::Tool { .. }
                | ObservationKind::McpCall { .. }
                | ObservationKind::WorkerSpawn(_)
                | ObservationKind::WorkerLaunch(_)
                | ObservationKind::Relationship { .. }
                | ObservationKind::ArtifactRevision(_)
        ) {
            continue;
        }
        let mut normalized = (*row).clone();
        original_turns.insert(
            (
                row.harness_id.as_str().to_owned(),
                row.identity.session_id.clone(),
                row.event_id.clone(),
                row.revision,
            ),
            row_turn.map(str::to_owned),
        );
        normalized.identity.turn_id = None;
        owned.push(normalized);
    }
    let normalized_owner = OutcomeScopeKey {
        turn_id: None,
        ..owner.clone()
    };
    let mut brief = reduce_completion_brief(
        &owned,
        &[],
        &[],
        &normalized_owner,
        snapshot_id,
        receipt,
        page_truncated,
    );
    restore_brief_turns(&mut brief, &original_turns);
    enrich_brief_from_evidence(&mut brief, evidence);
    brief.observed = project_observed_work(&brief, evidence, owner, snapshot_id, page_truncated);
    brief.scope = owner.clone();
    brief
}

fn owner_scope_rows<'a>(
    owner: &OutcomeScopeKey,
    evidence: &[&'a Observation],
) -> Vec<&'a Observation> {
    let owner_worker = owner
        .worker_id
        .as_deref()
        .filter(|worker| !worker.is_empty());
    let owner_turn = owner.turn_id.as_deref().filter(|turn| !turn.is_empty());
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        if row.harness_id != owner.source_id
            || row.identity.scope != ObservationScope::Session
            || row.identity.session_id.as_deref() != Some(owner.session_id.as_str())
        {
            continue;
        }
        let row_worker = row
            .identity
            .worker_id
            .as_deref()
            .filter(|worker| !worker.is_empty());
        if row_worker != owner_worker {
            continue;
        }
        let row_turn = row
            .identity
            .turn_id
            .as_deref()
            .filter(|turn| !turn.is_empty());
        if row_turn.is_some() && row_turn != owner_turn {
            continue;
        }
        let slot = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > slot.revision {
            *slot = row;
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|row| super::observation_order(row));
    rows
}

fn entry_matches_positions(
    entry: &WorkLogEntry,
    event_id: &str,
    revision: u32,
    operation_id: Option<&str>,
) -> bool {
    let invocation_match =
        entry.id.invocation.event_id == event_id && entry.id.invocation.revision == revision;
    let result_match = entry
        .id
        .result
        .as_ref()
        .is_some_and(|result| result.event_id == event_id && result.revision == revision);
    let operation_match =
        operation_id.is_some() && entry.id.operation_id.as_deref() == operation_id;
    invocation_match || result_match || operation_match
}

fn worklog_entry_matches_fact(entry: &WorkLogEntry, fact: &FactRef) -> bool {
    if entry.id.source_id != fact.source_id.as_str()
        || fact.session_id.as_deref() != Some(entry.id.session_id.as_str())
        || entry.id.worker_id != fact.worker_id
    {
        return false;
    }
    entry_matches_positions(
        entry,
        &fact.event_id,
        fact.revision,
        fact.operation_id.as_deref(),
    )
}

fn entry_route_fact(
    entry: &WorkLogEntry,
    rows: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> Option<FactRef> {
    let find = |event_id: &str, revision: u32| {
        rows.iter().rev().copied().find(|row| {
            row.harness_id.as_str() == entry.id.source_id
                && row.identity.session_id.as_deref() == Some(entry.id.session_id.as_str())
                && row.identity.worker_id.as_deref() == entry.id.worker_id.as_deref()
                && row.event_id == event_id
                && row.revision == revision
        })
    };
    let row = find(&entry.id.invocation.event_id, entry.id.invocation.revision)
        .or_else(|| {
            entry
                .id
                .result
                .as_ref()
                .and_then(|result| find(&result.event_id, result.revision))
        })
        .or_else(|| {
            entry.id.operation_id.as_ref().and_then(|operation| {
                rows.iter().rev().copied().find(|row| {
                    row.harness_id.as_str() == entry.id.source_id
                        && row.identity.session_id.as_deref() == Some(entry.id.session_id.as_str())
                        && row.identity.worker_id.as_deref() == entry.id.worker_id.as_deref()
                        && row.identity.operation_id.as_deref() == Some(operation.as_str())
                })
            })
        })?;
    Some(FactRef::from_observation(row, snapshot_id))
}

fn entry_safe_operation(entry: &WorkLogEntry) -> Option<String> {
    entry
        .operation
        .as_deref()
        .map(str::trim)
        .filter(|operation| {
            !operation.is_empty() && agenturm_kernel::is_valid_tool_operation(operation)
        })
        .map(str::to_owned)
}

fn observed_action_name(entry: &WorkLogEntry) -> String {
    match entry.action {
        WorkLogAction::Check => entry_safe_operation(entry).unwrap_or_else(|| {
            entry
                .check_category
                .as_deref()
                .map(|category| format!("{category} check"))
                .unwrap_or_else(|| "check".into())
        }),
        WorkLogAction::Command => {
            entry_safe_operation(entry).unwrap_or_else(|| "shell command".into())
        }
        WorkLogAction::FileOperation => {
            entry_safe_operation(entry).unwrap_or_else(|| "file operation".into())
        }
        WorkLogAction::FileEdit => {
            let verb = match entry_safe_operation(entry).as_deref() {
                Some("edit") => "edited".to_owned(),
                Some("write") => "wrote".to_owned(),
                Some("patch") => "patched".to_owned(),
                Some(other) => other.to_owned(),
                None => "edited".into(),
            };
            if let Some(counts) = entry.edit_counts {
                format!("{verb} file · {} (reported)", counts.summary())
            } else if let Some(files) = entry.reported_files {
                format!(
                    "{verb} {files} file{} (reported)",
                    if files == 1 { "" } else { "s" }
                )
            } else {
                format!("{verb} file (reported)")
            }
        }
        WorkLogAction::Mcp
        | WorkLogAction::Delegation
        | WorkLogAction::Permission
        | WorkLogAction::PullRequest
        | WorkLogAction::Diagnostic
        | WorkLogAction::UserRequest
        | WorkLogAction::Lifecycle => clean_label(&entry.label),
    }
}

fn worklog_result_word(result: WorkLogResult) -> &'static str {
    match result {
        WorkLogResult::Started => "started",
        WorkLogResult::Recorded => "recorded",
        WorkLogResult::Succeeded => "succeeded",
        WorkLogResult::Passed => "passed",
        WorkLogResult::Failed => "failed",
        WorkLogResult::Interrupted => "interrupted",
        WorkLogResult::Completed => "completed",
        WorkLogResult::Denied => "denied",
        WorkLogResult::Unknown => "result unknown",
    }
}

fn observed_action_text(entry: &WorkLogEntry) -> String {
    let name = observed_action_name(entry);
    match entry.action {
        WorkLogAction::FileEdit => name,
        WorkLogAction::Check => {
            let result = match entry.result {
                WorkLogResult::Passed => "passed",
                WorkLogResult::Failed => "failed",
                _ => worklog_result_word(entry.result),
            };
            format!("{name} {result}")
        }
        WorkLogAction::Diagnostic => match entry.result {
            WorkLogResult::Failed | WorkLogResult::Interrupted | WorkLogResult::Denied => {
                format!("{name} {}", worklog_result_word(entry.result))
            }
            _ => name,
        },
        WorkLogAction::Delegation
        | WorkLogAction::PullRequest
        | WorkLogAction::Permission
        | WorkLogAction::UserRequest => name,
        _ => format!("{name} {}", worklog_result_word(entry.result)),
    }
}

fn is_meaningful_work_action(action: WorkLogAction) -> bool {
    matches!(
        action,
        WorkLogAction::Command
            | WorkLogAction::Check
            | WorkLogAction::FileEdit
            | WorkLogAction::FileOperation
            | WorkLogAction::Mcp
            | WorkLogAction::PullRequest
            | WorkLogAction::Delegation
            | WorkLogAction::Diagnostic
    )
}

fn project_observed_work(
    brief: &CompletionBrief,
    evidence: &[&Observation],
    owner: &OutcomeScopeKey,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> ObservedWork {
    let rows = owner_scope_rows(owner, evidence);
    if rows.is_empty() {
        return ObservedWork::default();
    }
    let page = work_log::project_session(
        &rows,
        WorkAgent::new(owner.source_id.as_str(), owner.session_id.as_str()),
        snapshot_id.unwrap_or_else(|| ReadSnapshot::from(0)),
        page_truncated,
    );

    let mut named_actions = Vec::new();
    for entry in &page.entries {
        if entry.action == WorkLogAction::Lifecycle {
            continue;
        }
        let operation = entry_safe_operation(entry);
        let name = observed_action_name(entry);
        let (event_id, revision) = entry
            .id
            .result
            .as_ref()
            .map(|result| (result.event_id.clone(), result.revision))
            .unwrap_or_else(|| {
                (
                    entry.id.invocation.event_id.clone(),
                    entry.id.invocation.revision,
                )
            });
        named_actions.push(ObservedNamedAction {
            name,
            operation,
            action: entry.action,
            result: entry.result,
            event_id,
            revision,
            operation_id: entry.id.operation_id.clone(),
        });
    }

    let mut observed_checks = Vec::new();
    let mut by_category: BTreeMap<&str, &BriefCheck> = BTreeMap::new();
    for check in &brief.checks {
        if check.latest {
            by_category.insert(check.category.as_str(), check);
        }
    }
    if by_category.is_empty() {
        for check in &brief.checks {
            by_category.insert(check.category.as_str(), check);
        }
    }
    let mut selected_checks: Vec<&BriefCheck> = by_category.into_values().collect();
    selected_checks.sort_by_key(|check| {
        (
            check.fact.observed_at_unix_ns.unwrap_or(0),
            check.category.as_str(),
            check.fact.event_id.as_str(),
        )
    });
    for check in selected_checks {
        let entry = page.entries.iter().find(|entry| {
            entry.action == WorkLogAction::Check && worklog_entry_matches_fact(entry, &check.fact)
        });
        let operation = entry.and_then(entry_safe_operation);
        let name = match &operation {
            Some(operation) => operation.clone(),
            None => {
                let category = clean_label(&check.category);
                if category.is_empty() {
                    "check".into()
                } else {
                    format!("{category} check")
                }
            }
        };
        observed_checks.push(ObservedCheck {
            name,
            operation,
            result: check.result,
            stale: check.stale || check.chronology == DecisionCheckChronology::LaterReportedEdit,
            ordering_unknown: check.ordering_unknown
                || check.chronology == DecisionCheckChronology::UnknownOrdering,
            event_id: check.fact.event_id.clone(),
            revision: check.fact.revision,
            operation_id: check.fact.operation_id.clone(),
        });
    }

    let last_entry = page
        .entries
        .iter()
        .rev()
        .find(|entry| is_meaningful_work_action(entry.action));
    let last_action = last_entry.map(observed_action_text);
    let last_action_started =
        last_entry.is_some_and(|entry| entry.result == WorkLogResult::Started);
    let last_command = page
        .entries
        .iter()
        .rev()
        .find(|entry| entry.action == WorkLogAction::Command)
        .map(observed_action_text);
    let changes = page
        .entries
        .iter()
        .rev()
        .find(|entry| entry.action == WorkLogAction::FileEdit)
        .map(observed_action_text);

    let request_fact = rows.iter().rev().find_map(|row| match &row.kind {
        ObservationKind::Message { role } if role == "user" => {
            Some(FactRef::from_observation(row, snapshot_id))
        }
        ObservationKind::NativeRequest(request)
            if request.state == agenturm_kernel::native_review::NativeRequestState::Requested =>
        {
            Some(FactRef::from_observation(row, snapshot_id))
        }
        _ => None,
    });

    let linked_workers: BTreeSet<&str> = rows
        .iter()
        .filter_map(|row| match &row.kind {
            ObservationKind::WorkerSpawn(spawn) => Some(spawn.child_worker_id.as_str()),
            ObservationKind::WorkerLaunch(launch) => Some(launch.child_worker_id.as_str()),
            _ => None,
        })
        .collect();

    let explicit_start = rows
        .iter()
        .filter(|row| matches!(row.kind, ObservationKind::SessionStarted))
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .min();
    let earliest = rows
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .min();
    let latest = rows
        .iter()
        .map(|row| row.observed_at_unix_ns)
        .filter(|at| *at > 0)
        .max();
    let start = explicit_start.or_else(|| (!page_truncated).then_some(earliest).flatten());
    let outcome_at = brief
        .lifecycle
        .fact
        .as_ref()
        .and_then(|fact| fact.observed_at_unix_ns)
        .filter(|at| *at > 0);
    let end = match (latest, outcome_at) {
        (Some(latest), Some(outcome)) => Some(latest.max(outcome)),
        (latest, outcome) => latest.or(outcome),
    };
    let duration_ns = match (start, end) {
        (Some(start), Some(end)) if end > start => Some(end - start),
        _ => None,
    };

    let route = last_entry.and_then(|entry| {
        let kind = match entry.action {
            WorkLogAction::Check => BriefTargetKind::Check,
            WorkLogAction::FileEdit => BriefTargetKind::Change,
            WorkLogAction::UserRequest => BriefTargetKind::Request,
            _ => BriefTargetKind::Operation,
        };
        let fact = if entry.action == WorkLogAction::Check {
            brief
                .checks
                .iter()
                .find(|check| worklog_entry_matches_fact(entry, &check.fact))
                .map(|check| check.fact.clone())
                .or_else(|| entry_route_fact(entry, &rows, snapshot_id))
        } else {
            entry_route_fact(entry, &rows, snapshot_id)
        };
        fact.map(|fact| ObservedRoute { kind, fact })
    });

    ObservedWork {
        last_action,
        last_action_started,
        last_command,
        changes,
        checks: observed_checks,
        linked_workers: linked_workers.len(),
        duration_ns,
        request_fact,
        route,
        named_actions,
    }
}

fn restore_fact_turn(
    fact: &mut FactRef,
    original_turns: &BTreeMap<(String, Option<String>, String, u32), Option<String>>,
) -> bool {
    let key = (
        fact.source_id.as_str().to_owned(),
        fact.session_id.clone(),
        fact.event_id.clone(),
        fact.revision,
    );
    if let Some(turn_id) = original_turns.get(&key) {
        fact.turn_id = turn_id.clone();
        true
    } else {
        false
    }
}

fn restore_optional_artifact_turns(
    artifact: &mut Option<BriefArtifact>,
    original_turns: &BTreeMap<(String, Option<String>, String, u32), Option<String>>,
) {
    if let Some(artifact) = artifact {
        restore_fact_turn(&mut artifact.fact, original_turns);
    }
}

fn restore_reviewed_match_turns(
    matched: &mut ReviewedArtifactMatch,
    original_turns: &BTreeMap<(String, Option<String>, String, u32), Option<String>>,
) {
    match matched {
        ReviewedArtifactMatch::Exact { reviewed, linked } => {
            restore_fact_turn(&mut reviewed.fact, original_turns);
            restore_optional_artifact_turns(linked, original_turns);
        }
        ReviewedArtifactMatch::DifferentRevision { reviewed, linked }
        | ReviewedArtifactMatch::TimingOnly { reviewed, linked } => {
            restore_optional_artifact_turns(reviewed, original_turns);
            restore_optional_artifact_turns(linked, original_turns);
        }
        ReviewedArtifactMatch::Unknown { reviewed } => {
            restore_optional_artifact_turns(reviewed, original_turns);
        }
        ReviewedArtifactMatch::ConflictingOrNotExact => {}
    }
}

fn restore_brief_turns(
    brief: &mut CompletionBrief,
    original_turns: &BTreeMap<(String, Option<String>, String, u32), Option<String>>,
) {
    if let Some(change) = &mut brief.latest_change {
        restore_fact_turn(&mut change.fact, original_turns);
    }
    restore_optional_artifact_turns(&mut brief.reviewed_artifact.selected, original_turns);
    restore_optional_artifact_turns(&mut brief.reviewed_artifact.exact, original_turns);
    for check in &mut brief.checks {
        restore_fact_turn(&mut check.fact, original_turns);
        for fact in &mut check.changes_after {
            restore_fact_turn(fact, original_turns);
        }
        for fact in &mut check.failures_after {
            restore_fact_turn(fact, original_turns);
        }
        restore_reviewed_match_turns(&mut check.artifact_match, original_turns);
    }
    for incident in &mut brief.incidents {
        restore_fact_turn(&mut incident.original_fact, original_turns);
        for attempt in &mut incident.later_attempts {
            restore_fact_turn(&mut attempt.fact, original_turns);
        }
        for evidence in &mut incident.evidence {
            restore_fact_turn(&mut evidence.fact, original_turns);
        }
        if let Some(target) = &mut incident.target {
            let key = (
                target.source_id.clone(),
                Some(target.session_id.clone()),
                target.event_id.clone(),
                target.revision,
            );
            if let Some(turn_id) = original_turns.get(&key) {
                target.turn_id = turn_id.clone();
            }
        }
    }
    for recovered in &mut brief.recovered_attempts {
        restore_fact_turn(&mut recovered.incident_original_fact, original_turns);
        restore_fact_turn(&mut recovered.attempt.fact, original_turns);
    }
    if let Some(conflict) = &mut brief.unresolved_contradiction {
        for fact in &mut conflict.facts {
            restore_fact_turn(fact, original_turns);
        }
    }
    for conflict in &mut brief.conflicts {
        for fact in &mut conflict.facts {
            restore_fact_turn(fact, original_turns);
        }
    }
    if let Some(fact) = &mut brief.lifecycle.fact {
        restore_fact_turn(fact, original_turns);
    }
    for entry in &mut brief.chronology {
        restore_fact_turn(&mut entry.fact, original_turns);
    }
}

fn incident_occurrence(
    page: &IncidentPage,
    decision: &DecisionIncident,
    operation_label: &str,
) -> u32 {
    let target_fact = &decision.original.fact;
    let operation_id = decision
        .operation
        .as_ref()
        .map(|operation| operation.operation_id.as_str());
    let mut failures: Vec<&FactRef> = Vec::new();
    for candidate in &page.incidents {
        if candidate.decision.scope != decision.scope {
            continue;
        }
        let matches_operation = if let Some(operation_id) = operation_id {
            candidate
                .decision
                .operation
                .as_ref()
                .is_some_and(|operation| operation.operation_id == operation_id)
        } else {
            candidate.operation_label() == operation_label
        };
        if !matches_operation {
            continue;
        }
        for signal in &candidate.decision.original.signals {
            if signal.outcome() == IncidentResult::Failed {
                failures.push(signal.fact());
            }
        }
        if candidate.decision.original.outcome == IncidentResult::Failed {
            failures.push(&candidate.decision.original.fact);
        }
    }
    failures.sort_by(|left, right| {
        (
            left.observed_at_unix_ns.unwrap_or(0),
            left.event_id.as_str(),
            left.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns.unwrap_or(0),
                right.event_id.as_str(),
                right.revision,
            ))
    });
    failures.dedup_by(|left, right| {
        left.source_id == right.source_id
            && left.session_id == right.session_id
            && left.worker_id == right.worker_id
            && left.event_id == right.event_id
            && left.revision == right.revision
    });
    failures
        .iter()
        .position(|fact| {
            fact.source_id == target_fact.source_id
                && fact.session_id == target_fact.session_id
                && fact.worker_id == target_fact.worker_id
                && fact.event_id == target_fact.event_id
                && fact.revision == target_fact.revision
        })
        .map_or(1, |index| (index + 1) as u32)
}

fn enrich_brief_from_evidence(brief: &mut CompletionBrief, evidence: &[&Observation]) {
    for incident in &mut brief.incidents {
        let Some(target) = incident.target.as_mut() else {
            continue;
        };
        if target.turn_id.is_none()
            && let Some(operation_id) = target.operation_id.as_deref()
        {
            let mut turns: BTreeSet<&str> = BTreeSet::new();
            for row in evidence {
                if row.harness_id.as_str() == target.source_id
                    && row.identity.session_id.as_deref() == Some(target.session_id.as_str())
                    && row.identity.worker_id == target.worker_id
                    && row.identity.operation_id.as_deref() == Some(operation_id)
                    && let Some(turn) = row
                        .identity
                        .turn_id
                        .as_deref()
                        .filter(|turn| !turn.is_empty())
                {
                    turns.insert(turn);
                }
            }
            if turns.len() == 1 {
                target.turn_id = turns.into_iter().next().map(str::to_owned);
            }
        }
        let denied = evidence.iter().any(|row| {
            row.harness_id.as_str() == target.source_id
                && row.identity.session_id.as_deref() == Some(target.session_id.as_str())
                && row.identity.worker_id == target.worker_id
                && ((row.event_id == target.event_id && row.revision == target.revision)
                    || (target.operation_id.is_some()
                        && row.identity.operation_id == target.operation_id))
                && matches!(
                    &row.kind,
                    ObservationKind::Tool { result, .. }
                        | ObservationKind::McpCall { result, .. }
                        if result == "denied"
                )
        });
        if denied {
            incident.local_only = true;
        }
    }
}

fn build_completion_brief(
    owner: &OutcomeScopeKey,
    verdicts: &DecisionVerdictReduction,
    incidents: &DecisionIncidentReduction,
    revision_reduction: &RevisionVerificationReduction,
    receipt_view: ReceiptView<'_>,
    page_truncated: bool,
    incident_page: Option<&IncidentPage>,
) -> CompletionBrief {
    let verdict = verdicts.scope(owner);
    let revision_scope = revision_reduction.scope(owner);
    let effective_page_truncated =
        page_truncated || verdicts.page_truncated || revision_reduction.page_truncated;

    let selected_kernel = verdict
        .and_then(|value| value.verification.selected_artifact.as_ref())
        .or_else(|| revision_scope.and_then(|scope| scope.selected_artifact.as_ref()))
        .filter(|artifact| artifact.scope().as_ref() == Some(owner))
        .cloned();
    let exact_kernel = verdict
        .and_then(|value| value.verification.exact_selected_artifact.as_ref())
        .or_else(|| revision_scope.and_then(|scope| scope.exact_selected_artifact.as_ref()))
        .filter(|artifact| artifact.scope().as_ref() == Some(owner))
        .cloned();
    let selected_artifact = selected_kernel.as_ref().map(BriefArtifact::from_kernel);
    let exact_artifact = exact_kernel.as_ref().map(BriefArtifact::from_kernel);
    let reviewed_artifact =
        build_reviewed_artifact(selected_artifact.clone(), exact_artifact.clone());

    let lifecycle = build_lifecycle(verdict);
    let lifecycle_failed = matches!(
        lifecycle.state,
        Some(OutcomeState::Failed | OutcomeState::Interrupted)
    );

    let snapshot_id = incident_page
        .and_then(|page| page.snapshot_id)
        .or(incidents.snapshot_id)
        .or(verdicts.snapshot_id)
        .or(revision_reduction.snapshot_id);
    let owner_incidents_all: Vec<&DecisionIncident> = incidents
        .incidents
        .iter()
        .filter(|incident| incident.scope == *owner)
        .collect();
    let incidents_truncated_by_bound = owner_incidents_all.len() > MAX_BRIEF_INCIDENTS;
    let mut brief_incidents = Vec::new();
    let mut recovered_attempts = Vec::new();
    for incident in owner_incidents_all.iter().take(MAX_BRIEF_INCIDENTS) {
        let later_attempts: Vec<BriefAttempt> = incident
            .later_attempts
            .iter()
            .filter(|attempt| attempt.scope == *owner)
            .map(brief_attempt)
            .collect();
        if incident.is_recovered() {
            for attempt in incident.later_attempts.iter().filter(|attempt| {
                attempt.scope == *owner && attempt.outcome == IncidentResult::Passed
            }) {
                recovered_attempts.push(BriefRecoveredAttempt {
                    incident_original_fact: incident.original.fact.clone(),
                    attempt: brief_attempt(attempt),
                });
            }
        }
        let count = later_attempts
            .iter()
            .filter(|attempt| attempt.outcome == IncidentResult::Passed)
            .count();
        let plain_language = if incident.is_recovered() && count > 0 {
            if count == 1 {
                "An earlier failed attempt was recovered by one linked later passing attempt."
                    .into()
            } else {
                format!(
                    "An earlier failed attempt was recovered by {count} linked later passing attempts."
                )
            }
        } else {
            "An earlier failed attempt remains unresolved; no linked later passing attempt was recorded.".into()
        };
        let page_incident = incident_page.and_then(|page| {
            page.incidents
                .iter()
                .find(|candidate| candidate.decision.id == incident.id)
        });
        let d_target = if incident.state == IncidentState::Unresolved {
            page_incident
                .and_then(|candidate| candidate.target())
                .or_else(|| IncidentTarget::from_decision(incident))
        } else {
            None
        };
        let occurrence = match (page_incident, incident_page) {
            (Some(candidate), Some(page)) => {
                incident_occurrence(page, &candidate.decision, &candidate.operation_label())
            }
            _ => 1,
        };
        let target = d_target
            .as_ref()
            .map(|target| incident_target_from_page(owner, target, occurrence));
        let operation = target
            .as_ref()
            .and_then(|target| target.operation_label.clone())
            .filter(|label| !label.eq_ignore_ascii_case("Tool"))
            .or_else(|| incident_operation_label(incident));
        let cause = target
            .as_ref()
            .and_then(|target| target.cause_label.clone());
        let local_only = cause
            .as_deref()
            .is_some_and(|cause| cause.to_ascii_lowercase().contains("denied"));
        let operation_id = target
            .as_ref()
            .and_then(|target| target.operation_id.clone())
            .or_else(|| {
                incident
                    .operation
                    .as_ref()
                    .map(|operation| operation.operation_id.clone())
            });
        let blocker = page_incident.and_then(|candidate| candidate.recovery.blocker);
        brief_incidents.push(BriefIncident {
            state: incident.state,
            original_outcome: incident.original.outcome,
            original_fact: incident.original.fact.clone(),
            observed_at_unix_ns: incident.observed_at_unix_ns,
            later_attempts,
            later_attempts_truncated: incident.later_attempts_truncated,
            evidence: incident.evidence.clone(),
            evidence_truncated: incident.evidence_truncated,
            plain_language,
            operation,
            operation_id,
            cause,
            target,
            local_only,
            blocker,
        });
    }
    let has_unresolved_incident = brief_incidents
        .iter()
        .any(|incident| incident.state == IncidentState::Unresolved);
    let has_recovered_incident = brief_incidents
        .iter()
        .any(|incident| incident.state == IncidentState::Recovered);

    let mut brief_checks = Vec::new();
    if let Some(value) = verdict {
        for check in &value.verification.checks {
            if check.key.scope != *owner || !fact_in_owner(&check.fact, owner) {
                continue;
            }
            let assessment = revision_scope.and_then(|scope| {
                scope.checks.iter().find(|assessment| {
                    assessment.key.scope == *owner
                        && assessment.key.check == check.key.check
                        && same_fact_identity(&assessment.fact, &check.fact)
                })
            });
            let latest = value.verification.latest_checks.iter().any(|candidate| {
                candidate.key.check == check.key.check
                    && same_fact_identity(&candidate.fact, &check.fact)
            });
            brief_checks.push(build_brief_check(
                check,
                assessment,
                latest,
                exact_artifact.as_ref(),
                selected_artifact.as_ref(),
            ));
        }
    }
    if brief_checks.is_empty()
        && let Some(scope) = revision_scope
    {
        for assessment in &scope.checks {
            if assessment.key.scope != *owner || !fact_in_owner(&assessment.fact, owner) {
                continue;
            }
            brief_checks.push(build_brief_check_from_assessment(
                assessment,
                exact_artifact.as_ref(),
                selected_artifact.as_ref(),
            ));
        }
    }
    brief_checks.sort_by(|left, right| {
        (
            left.observed_at_unix_ns.is_none(),
            left.observed_at_unix_ns.unwrap_or(0),
            left.category.as_str(),
            left.fact.event_id.as_str(),
            left.fact.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns.is_none(),
                right.observed_at_unix_ns.unwrap_or(0),
                right.category.as_str(),
                right.fact.event_id.as_str(),
                right.fact.revision,
            ))
    });
    let mut checks_truncated = false;
    if brief_checks.len() > MAX_BRIEF_CHECKS {
        let drop_count = brief_checks.len() - MAX_BRIEF_CHECKS;
        brief_checks.drain(..drop_count);
        checks_truncated = true;
    }

    let mut change_facts: Vec<FactRef> = Vec::new();
    if let Some(value) = verdict {
        for reference in &value.evidence_refs {
            if reference.kind == EvidenceReferenceKind::Change {
                push_owner_fact(&mut change_facts, &reference.fact, owner);
            }
        }
        for check in &value.verification.checks {
            for change in &check.changes_after {
                push_owner_fact(&mut change_facts, change, owner);
            }
        }
    }
    if let Some(scope) = revision_scope {
        for reference in &scope.evidence_refs {
            if reference.kind == EvidenceReferenceKind::Change {
                push_owner_fact(&mut change_facts, &reference.fact, owner);
            }
        }
        for check in &scope.checks {
            for change in &check.changes_after {
                push_owner_fact(&mut change_facts, change, owner);
            }
        }
    }

    let decision_state = verdict.map(|value| value.verification.state);
    let revision_verdict = revision_scope.map(|scope| scope.verdict);
    let revision_status = revision_scope.map(|scope| scope.verification_status);

    let latest_pass_check = latest_passing_check(&brief_checks);
    let latest_change = select_latest_change(
        &change_facts,
        &brief_checks,
        latest_pass_check,
        exact_artifact.as_ref(),
        decision_state,
    );

    let latest_pass_time = brief_checks
        .iter()
        .filter(|check| check.result == CheckResult::Passed)
        .filter_map(|check| check.observed_at_unix_ns)
        .max();
    let receipt_later_change_warning =
        receipt_later_change_warning(&receipt_view, latest_pass_time, &change_facts);

    let chronology_build = build_chronology(
        owner,
        verdict,
        revision_scope,
        &reviewed_artifact,
        &brief_checks,
        &change_facts,
        &brief_incidents,
        &receipt_view,
    );
    let chronology = chronology_build.entries;
    let chronology_truncated = chronology_build.truncated;
    let chronology_order_known = !chronology.is_empty() && chronology.iter().all(|e| e.order_known);
    let matched_sequence_entries = chronology_build.matched_sequence_entries;

    let any_latest_failed = brief_checks
        .iter()
        .any(|check| check.latest && check.result == CheckResult::Failed);
    let any_latest_stale = brief_checks.iter().any(|check| {
        check.latest
            && (check.stale || check.chronology == DecisionCheckChronology::LaterReportedEdit)
    });
    let latest_failed_category = brief_checks
        .iter()
        .find(|check| check.latest && check.result == CheckResult::Failed)
        .map(|check| clean_label(&check.category));

    let ordering_unknown = decision_state == Some(DecisionVerificationState::UnknownOrdering)
        || brief_checks.iter().any(|check| {
            check.ordering_unknown || check.chronology == DecisionCheckChronology::UnknownOrdering
        })
        || latest_change
            .as_ref()
            .is_some_and(|change| change.relation == BriefChangeRelation::OrderingUnknown)
        || revision_scope
            .is_some_and(|scope| scope.coverage.has_gap(RevisionEvidenceGap::OrderingUnknown));

    let later_change_warning = decision_state == Some(DecisionVerificationState::LaterReportedEdit)
        || revision_verdict == Some(RevisionVerdict::PassedBeforeLaterChange)
        || any_latest_stale
        || latest_change.as_ref().is_some_and(|change| {
            matches!(
                change.relation,
                BriefChangeRelation::AfterPassingCheck { .. }
                    | BriefChangeRelation::ArtifactDiffersFromPassingCheck { .. }
            )
        })
        || receipt_later_change_warning.is_some();

    let completion_claimed = lifecycle.state == Some(OutcomeState::Completed);
    let intermittent_resolved = has_recovered_incident
        && !has_unresolved_incident
        && !any_latest_failed
        && !any_latest_stale
        && decision_state != Some(DecisionVerificationState::LaterReportedEdit)
        && revision_verdict != Some(RevisionVerdict::PassedBeforeLaterChange);

    let (receipt_verdict_conflict, receipt_artifact_conflict) =
        receipt_conflicts(&receipt_view, revision_verdict, selected_artifact.as_ref());
    let receipt_conflict = receipt_verdict_conflict
        .clone()
        .or_else(|| receipt_artifact_conflict.clone());

    let mut conflicts: Vec<BriefConflict> = Vec::new();
    let mut conflicts_truncated = false;
    if let Some(scope) = revision_scope {
        for contradiction in &scope.contradictions {
            if contradiction.kind == CompletionContradictionKind::IntermittentAttempts
                && intermittent_resolved
            {
                continue;
            }
            conflicts.push(conflict_from_kernel(contradiction, owner));
        }
    }
    if let Some(category) = latest_failed_category.clone() {
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::FailedCheck,
                check_category: Some(category.clone()),
                worker_scope: None,
                facts: brief_checks
                    .iter()
                    .filter(|check| check.latest && check.result == CheckResult::Failed)
                    .map(|check| check.fact.clone())
                    .collect(),
                facts_truncated: false,
                plain_language: format!(
                    "The latest recorded {} failed, so completion is not supported.",
                    category_phrase(Some(&category))
                ),
            },
        );
    }
    if later_change_warning
        && !conflicts.iter().any(|conflict| {
            matches!(
                conflict.kind,
                BriefConflictKind::StaleCheck | BriefConflictKind::LaterChangeAfterPass
            )
        })
    {
        let category = latest_change
            .as_ref()
            .and_then(|change| match &change.relation {
                BriefChangeRelation::AfterPassingCheck { check_category }
                | BriefChangeRelation::ArtifactDiffersFromPassingCheck { check_category } => {
                    check_category.clone()
                }
                _ => None,
            });
        let facts = latest_change
            .as_ref()
            .map(|change| vec![change.fact.clone()])
            .unwrap_or_default();
        let plain = if let Some(warning) = &receipt_later_change_warning {
            warning.clone()
        } else if let Some(category) = &category {
            format!(
                "A later recorded change happened after {} passed, so the latest change is not covered by that pass.",
                category_phrase(Some(category))
            )
        } else {
            "A passing check was followed by a later recorded change, so the latest change is not covered by that pass.".into()
        };
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::LaterChangeAfterPass,
                check_category: category,
                worker_scope: None,
                facts,
                facts_truncated: false,
                plain_language: plain,
            },
        );
    }
    if lifecycle_failed {
        let state = lifecycle
            .state
            .map(outcome_state_label)
            .unwrap_or("unknown");
        let cause = lifecycle
            .reason_code
            .as_deref()
            .map(|code| format!(" Recorded cause code: {code}."))
            .unwrap_or_else(|| {
                " No cause code was retained; the cause is unknown and not inferred.".into()
            });
        let mut facts = Vec::new();
        if let Some(fact) = &lifecycle.fact {
            facts.push(fact.clone());
        }
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::LifecycleFailure,
                check_category: None,
                worker_scope: None,
                facts,
                facts_truncated: false,
                plain_language: format!(
                    "The recorded agent outcome is {state}; completion is not supported.{cause}"
                ),
            },
        );
    }
    if has_unresolved_incident {
        let facts: Vec<FactRef> = brief_incidents
            .iter()
            .filter(|incident| incident.state == IncidentState::Unresolved)
            .take(4)
            .map(|incident| incident.original_fact.clone())
            .collect();
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::UnresolvedFailureIncident,
                check_category: None,
                worker_scope: None,
                facts,
                facts_truncated: false,
                plain_language:
                    "An earlier failed attempt has no linked passing recovery, so the failure remains unresolved."
                        .into(),
            },
        );
    }
    for check in brief_checks.iter().filter(|check| check.latest) {
        match &check.artifact_match {
            ReviewedArtifactMatch::DifferentRevision { .. } => {
                let mut facts = vec![check.fact.clone()];
                if let ReviewedArtifactMatch::DifferentRevision {
                    reviewed: Some(reviewed),
                    linked: Some(linked),
                } = &check.artifact_match
                {
                    facts.push(reviewed.fact.clone());
                    facts.push(linked.fact.clone());
                }
                push_conflict(
                    &mut conflicts,
                    BriefConflict {
                        kind: BriefConflictKind::ArtifactMismatch,
                        check_category: Some(clean_label(&check.category)),
                        worker_scope: None,
                        facts,
                        facts_truncated: false,
                        plain_language: format!(
                            "For {}, {}.",
                            category_phrase(Some(&clean_label(&check.category))),
                            check.artifact_match.plain_language()
                        ),
                    },
                );
            }
            ReviewedArtifactMatch::ConflictingOrNotExact => {
                push_conflict(
                    &mut conflicts,
                    BriefConflict {
                        kind: BriefConflictKind::ArtifactMismatch,
                        check_category: Some(clean_label(&check.category)),
                        worker_scope: None,
                        facts: vec![check.fact.clone()],
                        facts_truncated: false,
                        plain_language: format!(
                            "For {}, the artifact link is conflicting or not exact, so the check is not an exact match for the reviewed artifact.",
                            category_phrase(Some(&clean_label(&check.category)))
                        ),
                    },
                );
            }
            ReviewedArtifactMatch::TimingOnly { .. } | ReviewedArtifactMatch::Unknown { .. } => {
                let plain = match &check.artifact_match {
                    ReviewedArtifactMatch::TimingOnly { .. } => format!(
                        "For {}, no recorded artifact link names the reviewed artifact; only timing is known, so this is not an exact artifact match.",
                        category_phrase(Some(&clean_label(&check.category)))
                    ),
                    _ => format!(
                        "For {}, no recorded artifact link or usable timing ties the check to the reviewed artifact.",
                        category_phrase(Some(&clean_label(&check.category)))
                    ),
                };
                push_conflict(
                    &mut conflicts,
                    BriefConflict {
                        kind: BriefConflictKind::MissingExactLink,
                        check_category: Some(clean_label(&check.category)),
                        worker_scope: None,
                        facts: vec![check.fact.clone()],
                        facts_truncated: false,
                        plain_language: plain,
                    },
                );
            }
            ReviewedArtifactMatch::Exact { .. } => {}
        }
    }
    if ordering_unknown
        && !conflicts
            .iter()
            .any(|conflict| conflict.kind == BriefConflictKind::MissingOrdering)
    {
        let mut facts = Vec::new();
        for check in &brief_checks {
            if check.ordering_unknown
                || check.chronology == DecisionCheckChronology::UnknownOrdering
            {
                facts.push(check.fact.clone());
            }
        }
        if let Some(change) = &latest_change {
            facts.push(change.fact.clone());
        }
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::MissingOrdering,
                check_category: brief_checks
                    .iter()
                    .find(|check| {
                        check.ordering_unknown
                            || check.chronology == DecisionCheckChronology::UnknownOrdering
                    })
                    .map(|check| clean_label(&check.category)),
                worker_scope: None,
                facts,
                facts_truncated: false,
                plain_language: "The recorded times are missing or tied, so the check and change cannot be ordered; the pass cannot be shown to cover the latest change.".into(),
            },
        );
    }
    if let Some(message) = receipt_verdict_conflict {
        conflicts.push(BriefConflict {
            kind: BriefConflictKind::ReceiptClaimConflict,
            check_category: None,
            worker_scope: None,
            facts: Vec::new(),
            facts_truncated: false,
            plain_language: message,
        });
    }
    if let Some(message) = receipt_artifact_conflict {
        conflicts.push(BriefConflict {
            kind: BriefConflictKind::ReceiptClaimConflict,
            check_category: Some("reviewed_artifact".into()),
            worker_scope: None,
            facts: Vec::new(),
            facts_truncated: false,
            plain_language: message,
        });
    }
    if let Some(warning) = &receipt_later_change_warning
        && !conflicts.iter().any(|conflict| {
            matches!(
                conflict.kind,
                BriefConflictKind::StaleCheck | BriefConflictKind::LaterChangeAfterPass
            )
        })
    {
        conflicts.push(BriefConflict {
            kind: BriefConflictKind::LaterChangeAfterPass,
            check_category: None,
            worker_scope: None,
            facts: Vec::new(),
            facts_truncated: false,
            plain_language: warning.clone(),
        });
    }
    if adds_no_checks_conflict(completion_claimed, &brief_checks, &conflicts) {
        push_conflict(
            &mut conflicts,
            BriefConflict {
                kind: BriefConflictKind::NoApplicableCheck,
                check_category: None,
                worker_scope: None,
                facts: lifecycle.fact.clone().into_iter().collect(),
                facts_truncated: false,
                plain_language:
                    "Reported completion has no applicable check recorded in the complete scope."
                        .into(),
            },
        );
    }

    conflicts.sort_by(|left, right| {
        (
            left.kind.priority(),
            left.kind.label(),
            left.check_category.as_deref(),
        )
            .cmp(&(
                right.kind.priority(),
                right.kind.label(),
                right.check_category.as_deref(),
            ))
    });
    if conflicts.len() > MAX_BRIEF_CONFLICTS {
        conflicts.truncate(MAX_BRIEF_CONFLICTS);
        conflicts_truncated = true;
    }
    let unresolved_contradiction = conflicts.first().cloned();

    let coverage = build_coverage(
        effective_page_truncated,
        verdict,
        revision_scope,
        incidents,
        &receipt_view,
        checks_truncated,
        chronology_truncated,
        conflicts_truncated,
        incidents_truncated_by_bound,
    );

    // A historical operation failure does not turn a completed run into a
    // failed run; it stays a recorded operation concern on its own lead.
    let completed_outcome = lifecycle.state == Some(OutcomeState::Completed);
    let failed_flag = decision_state.is_some_and(|state| {
        matches!(
            state,
            DecisionVerificationState::FailedCheck | DecisionVerificationState::LaterFailure
        )
    }) || revision_verdict == Some(RevisionVerdict::FailedForRecordedRevision)
        || any_latest_failed
        || (has_unresolved_incident && !completed_outcome)
        || lifecycle_failed;
    let checks_unsupported = decision_state == Some(DecisionVerificationState::ChecksUnsupported)
        || verdict.and_then(|value| value.coverage.checks_capture)
            == Some(CaptureState::Unsupported);
    let no_checks_status = brief_checks.is_empty()
        && (decision_state == Some(DecisionVerificationState::NoChecks)
            || revision_verdict == Some(RevisionVerdict::NoApplicableCheckRecorded));
    let has_evidence = verdict.is_some()
        || revision_scope.is_some()
        || !brief_incidents.is_empty()
        || receipt_view.matched_scope
        || (receipt_view.owner_matched && receipt_view.verdict.is_some());

    let revision_exact_pass = revision_verdict == Some(RevisionVerdict::PassedForRecordedRevision);
    let decision_pass_ok = matches!(
        decision_state,
        None | Some(DecisionVerificationState::PassAfterChange)
    );
    let latest_checks_exact = brief_checks.iter().any(|check| check.latest)
        && brief_checks
            .iter()
            .filter(|check| check.latest)
            .all(|check| check.result == CheckResult::Passed && check.artifact_match.is_exact());
    let clean_pass = revision_exact_pass
        && decision_pass_ok
        && latest_checks_exact
        && !failed_flag
        && !later_change_warning
        && !ordering_unknown
        && coverage.complete
        && conflicts.is_empty()
        && !lifecycle_failed
        && !has_unresolved_incident;
    let has_receipt_conflict = conflicts
        .iter()
        .any(|conflict| conflict.kind == BriefConflictKind::ReceiptClaimConflict);

    let status = if !has_evidence {
        CompletionBriefStatus::NoEvidence
    } else if failed_flag {
        CompletionBriefStatus::Failed
    } else if later_change_warning {
        CompletionBriefStatus::LaterChangeWarning
    } else if ordering_unknown {
        CompletionBriefStatus::UnknownOrdering
    } else if checks_unsupported {
        CompletionBriefStatus::ChecksUnsupported
    } else if coverage.partial {
        CompletionBriefStatus::PartialCapture
    } else if no_checks_status {
        CompletionBriefStatus::NoApplicableCheck
    } else if has_receipt_conflict {
        CompletionBriefStatus::ConflictingClaims
    } else if clean_pass {
        CompletionBriefStatus::RecordedRevisionPass
    } else {
        CompletionBriefStatus::Unverified
    };

    let missing_cause = select_missing_cause(
        status,
        ordering_unknown,
        &lifecycle,
        lifecycle_failed,
        checks_unsupported,
        coverage.partial,
        no_checks_status,
        &brief_checks,
        exact_artifact.as_ref(),
        selected_artifact.as_ref(),
        revision_scope.is_some(),
        receipt_conflict.is_some(),
        &latest_change,
        &receipt_later_change_warning,
        any_latest_failed,
        &latest_failed_category,
    );

    let next_step = select_next_step(
        status,
        &latest_failed_category,
        &brief_checks,
        &latest_change,
        &receipt_later_change_warning,
        missing_cause.as_ref(),
        has_receipt_conflict,
    );

    let mismatch_summary =
        if status == CompletionBriefStatus::RecordedRevisionPass && conflicts.is_empty() {
            None
        } else if let Some(primary) = &unresolved_contradiction {
            Some(primary.plain_language.clone())
        } else {
            Some(default_mismatch_summary(
                status,
                missing_cause.as_ref(),
                &latest_failed_category,
                &lifecycle,
            ))
        };

    let headline = build_headline(
        status,
        &latest_change,
        &receipt_later_change_warning,
        &latest_failed_category,
        &latest_pass_check_category(&brief_checks),
        &lifecycle,
        &brief_checks,
    );

    let verification = BriefVerification {
        decision_state,
        revision_verdict,
        verification_status: revision_status,
        exact_recorded_revision_verdict: revision_verdict
            .is_some_and(RevisionVerdict::is_exact_recorded_revision),
        current_worktree_verified: false,
    };

    let receipt = BriefReceiptCheck {
        available: receipt_view.available,
        matched_scope: receipt_view.matched_scope,
        receipt_verdict: receipt_view.verdict,
        kernel_verdict: revision_verdict.map(RevisionVerdict::as_str),
        agrees_with_kernel: receipt_view
            .verdict
            .map(|receipt| Some(receipt) == revision_verdict.map(RevisionVerdict::as_str)),
        receipt_next_action: receipt_view.next_human_action.map(clean_text),
        historical: receipt_view.historical,
        page_truncated: receipt_view.page_truncated,
        coverage_complete: receipt_view.coverage_complete,
        unresolved_links: receipt_view.unresolved_links,
        unattached_artifact_revisions: receipt_view.unattached_artifact_revisions,
        unattached_links: receipt_view.unattached_links,
        recorded_sequence_entries: receipt_view.sequence.len(),
        matched_sequence_entries,
        unmatched_later_change_warning: receipt_later_change_warning,
        conflict: receipt_conflict,
    };

    CompletionBrief {
        scope: owner.clone(),
        snapshot_id,
        status,
        headline,
        mismatch_summary,
        latest_change,
        reviewed_artifact,
        checks: brief_checks,
        incidents: brief_incidents,
        recovered_attempts,
        unresolved_contradiction,
        conflicts,
        next_step,
        lifecycle,
        verification,
        chronology,
        chronology_order_known,
        chronology_truncated,
        missing_cause,
        receipt,
        coverage,
        limitations: vec![
            BRIEF_LIMITATION,
            "Artifact association is exact only for a recorded source link to the same artifact kind and known revision.",
            BRIEF_UNRECORDED_LIMITATION,
        ],
        observed: ObservedWork::default(),
    }
}

fn build_reviewed_artifact(
    selected: Option<BriefArtifact>,
    exact: Option<BriefArtifact>,
) -> ReviewedArtifactBrief {
    let explanation = if let Some(exact) = &exact {
        format!(
            "Reviewed {} is the exact recorded artifact for this scope; this describes retained evidence, not the present checkout.",
            exact.label()
        )
    } else if let Some(selected) = &selected {
        format!(
            "Reviewed {} is selected, but its revision or origin is not exact; an exact artifact match is unknown.",
            selected.label()
        )
    } else {
        "No recorded artifact revision is selected for this scope.".into()
    };
    ReviewedArtifactBrief {
        selected,
        exact,
        explanation,
    }
}

fn build_lifecycle(verdict: Option<&DecisionVerdict>) -> BriefLifecycle {
    let Some(verdict) = verdict else {
        return BriefLifecycle {
            value_state: BriefRecordedValueState::Unknown,
            state: None,
            reason_code: None,
            fact: None,
            plain_language:
                "No agent outcome is retained in the supplied verdict facts for this exact scope."
                    .into(),
            missing_cause_explanation: Some(
                "No recorded agent outcome was supplied for this exact scope.".into(),
            ),
        };
    };
    match &verdict.lifecycle {
        SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) => {
            let value_state = if matches!(&verdict.lifecycle, SummaryValue::Known(_)) {
                BriefRecordedValueState::Known
            } else {
                BriefRecordedValueState::Partial
            };
            let reason_code = outcome.reason_code.as_deref().and_then(safe_reason_code);
            let mut plain = format!(
                "Recorded agent outcome: {}.",
                outcome_state_label(outcome.state)
            );
            let mut missing_cause_explanation = None;
            if matches!(
                outcome.state,
                OutcomeState::Failed | OutcomeState::Interrupted
            ) {
                if let Some(reason) = &reason_code {
                    plain.push_str(&format!(" Recorded cause code: {reason}."));
                } else {
                    plain.push_str(
                        " No cause code was retained; the failure cause is unknown and not inferred.",
                    );
                    missing_cause_explanation = Some(
                        "The recorded failure has no retained cause code; the cause is unknown and not inferred."
                            .into(),
                    );
                }
            }
            BriefLifecycle {
                value_state,
                state: Some(outcome.state),
                reason_code,
                fact: Some(outcome.fact.clone()),
                plain_language: plain,
                missing_cause_explanation,
            }
        }
        SummaryValue::Absent => BriefLifecycle {
            value_state: BriefRecordedValueState::Absent,
            state: None,
            reason_code: None,
            fact: None,
            plain_language: "No agent outcome is recorded for this exact scope.".into(),
            missing_cause_explanation: Some(
                "The recorded outcome is explicitly absent for this exact scope.".into(),
            ),
        },
        SummaryValue::Unknown => BriefLifecycle {
            value_state: BriefRecordedValueState::Unknown,
            state: None,
            reason_code: None,
            fact: None,
            plain_language: "The agent outcome is unknown for this exact scope.".into(),
            missing_cause_explanation: Some(
                "No usable recorded agent outcome is retained for this exact scope.".into(),
            ),
        },
        SummaryValue::Withheld => BriefLifecycle {
            value_state: BriefRecordedValueState::Withheld,
            state: None,
            reason_code: None,
            fact: None,
            plain_language: "The agent outcome is withheld at this boundary.".into(),
            missing_cause_explanation: Some(
                "The recorded agent outcome and any cause are withheld at this boundary.".into(),
            ),
        },
        SummaryValue::NotApplicable => BriefLifecycle {
            value_state: BriefRecordedValueState::NotApplicable,
            state: None,
            reason_code: None,
            fact: None,
            plain_language: "An agent outcome does not apply to this exact scope.".into(),
            missing_cause_explanation: None,
        },
    }
}

fn brief_attempt(attempt: &IncidentAttempt) -> BriefAttempt {
    let noun = attempt
        .signals
        .first()
        .map(signal_noun)
        .unwrap_or("attempt");
    let outcome = match attempt.outcome {
        IncidentResult::Failed => "failed",
        IncidentResult::Passed => "passed",
        IncidentResult::Unknown => "result unknown",
    };
    BriefAttempt {
        outcome: attempt.outcome,
        fact: attempt.fact.clone(),
        observed_at_unix_ns: attempt.observed_at_unix_ns,
        plain_language: format!("Recorded {noun} {outcome}."),
    }
}

fn signal_noun(signal: &IncidentSignal) -> &'static str {
    match signal {
        IncidentSignal::Tool { .. } => "tool attempt",
        IncidentSignal::McpCall { .. } => "MCP call attempt",
        IncidentSignal::Check { .. } => "check attempt",
    }
}

/// Safe operation name for an incident derived only from typed admitted
/// signals. Generic tool records keep `None` so the Overview uses the exact
/// fallback sentence instead of inventing an operation name.
fn known_operation_label(label: Option<&str>) -> Option<String> {
    let label = label?.trim();
    (!label.is_empty() && !label.eq_ignore_ascii_case("Tool")).then(|| label.to_owned())
}

fn incident_operation_label(incident: &DecisionIncident) -> Option<String> {
    let signals = &incident.original.signals;
    if signals.iter().any(|signal| {
        matches!(
            signal,
            IncidentSignal::Tool {
                action_kind: WorkActionKind::Command,
                ..
            }
        )
    }) {
        return Some("Shell command".into());
    }
    let checks: Vec<String> = signals
        .iter()
        .filter_map(|signal| match signal {
            IncidentSignal::Check { category, .. } => {
                let category = clean_label(category);
                (!category.is_empty()).then_some(category)
            }
            _ => None,
        })
        .collect();
    if !checks.is_empty() {
        if checks.len() == 1 {
            return Some(format!("Check '{}'", checks[0]));
        }
        let listed = checks
            .iter()
            .map(|category| format!("'{category}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!("Checks {listed}"));
    }
    if signals
        .iter()
        .any(|signal| matches!(signal, IncidentSignal::McpCall { .. }))
    {
        return Some("MCP call".into());
    }
    if signals.iter().any(|signal| {
        matches!(
            signal,
            IncidentSignal::Tool {
                action_kind: WorkActionKind::FileOperation,
                ..
            }
        )
    }) {
        return Some("File tool".into());
    }
    None
}

fn association_for(
    binding: DecisionArtifactBinding,
    linked: Option<&ArtifactRevision>,
    exact_artifact: Option<&BriefArtifact>,
    selected_artifact: Option<&BriefArtifact>,
) -> ReviewedArtifactMatch {
    let linked = linked.map(BriefArtifact::from_kernel);
    match binding {
        DecisionArtifactBinding::SourceLinked => {
            if let Some(reviewed) = exact_artifact.or(selected_artifact) {
                ReviewedArtifactMatch::Exact {
                    reviewed: reviewed.clone(),
                    linked,
                }
            } else {
                ReviewedArtifactMatch::Unknown { reviewed: None }
            }
        }
        DecisionArtifactBinding::OtherRevision => {
            if let (Some(reviewed), Some(linked_artifact)) =
                (exact_artifact.cloned(), linked.clone())
                && !reviewed.same_exact_revision(&linked_artifact)
            {
                ReviewedArtifactMatch::DifferentRevision {
                    reviewed: Some(reviewed),
                    linked: Some(linked_artifact),
                }
            } else {
                ReviewedArtifactMatch::Unknown {
                    reviewed: selected_artifact
                        .cloned()
                        .or_else(|| exact_artifact.cloned()),
                }
            }
        }
        DecisionArtifactBinding::Conflicting => ReviewedArtifactMatch::ConflictingOrNotExact,
        DecisionArtifactBinding::TimingOnly => ReviewedArtifactMatch::TimingOnly {
            reviewed: exact_artifact
                .cloned()
                .or_else(|| selected_artifact.cloned()),
            linked: linked.clone(),
        },
        DecisionArtifactBinding::Absent => ReviewedArtifactMatch::Unknown {
            reviewed: selected_artifact
                .cloned()
                .or_else(|| exact_artifact.cloned()),
        },
    }
}

fn build_brief_check(
    check: &DecisionCheck,
    assessment: Option<&RevisionCheckAssessment>,
    latest: bool,
    exact_artifact: Option<&BriefArtifact>,
    selected_artifact: Option<&BriefArtifact>,
) -> BriefCheck {
    let linked = check
        .linked_artifact
        .as_ref()
        .or_else(|| assessment.and_then(|assessment| assessment.linked_artifact.as_ref()));
    let artifact_match = association_for(check.binding, linked, exact_artifact, selected_artifact);
    let matches_reviewed_artifact = artifact_match.is_exact();
    let category = clean_label(&check.key.check);
    let mut explanation = format!("Check '{category}' {}.", check_result_label(check.result));
    explanation.push(' ');
    explanation.push_str(&artifact_match.plain_language());
    if check.stale || check.chronology == DecisionCheckChronology::LaterReportedEdit {
        explanation.push_str(" A later recorded change is not covered by this pass.");
    }
    if check.ordering_unknown || check.chronology == DecisionCheckChronology::UnknownOrdering {
        explanation.push_str(" The check and change order is unknown from recorded times.");
    }
    if !check.failures_after.is_empty() {
        explanation.push_str(" A later failure was recorded after this check.");
    }
    BriefCheck {
        category,
        result: check.result,
        fact: check.fact.clone(),
        observed_at_unix_ns: fact_time(&check.fact),
        latest,
        binding: check.binding,
        chronology: check.chronology,
        stale: check.stale,
        ordering_unknown: check.ordering_unknown,
        changes_after: check.changes_after.clone(),
        failures_after: check.failures_after.clone(),
        revision_verdict: assessment.map(|assessment| assessment.verdict),
        link_state: assessment.map(|assessment| assessment.link_state),
        matches_reviewed_artifact,
        artifact_match,
        explanation,
    }
}

fn build_brief_check_from_assessment(
    assessment: &RevisionCheckAssessment,
    exact_artifact: Option<&BriefArtifact>,
    selected_artifact: Option<&BriefArtifact>,
) -> BriefCheck {
    let binding = match assessment.link_state {
        RevisionLinkState::Exact
            if assessment.matches_selected_artifact && exact_artifact.is_some() =>
        {
            DecisionArtifactBinding::SourceLinked
        }
        RevisionLinkState::Exact => DecisionArtifactBinding::OtherRevision,
        RevisionLinkState::Conflicting | RevisionLinkState::NonExact => {
            DecisionArtifactBinding::Conflicting
        }
        RevisionLinkState::Missing => {
            let check_time = fact_time(&assessment.fact);
            let artifact_time = exact_artifact.and_then(|artifact| fact_time(&artifact.fact));
            if check_time.is_some() && artifact_time.is_some() {
                DecisionArtifactBinding::TimingOnly
            } else {
                DecisionArtifactBinding::Absent
            }
        }
    };
    let chronology = match assessment.result {
        CheckResult::Failed => DecisionCheckChronology::Failed,
        CheckResult::Unknown => DecisionCheckChronology::UnknownOrdering,
        CheckResult::Passed => {
            if assessment.stale {
                DecisionCheckChronology::LaterReportedEdit
            } else if assessment.ordering_unknown {
                DecisionCheckChronology::UnknownOrdering
            } else {
                DecisionCheckChronology::PassAfterChange
            }
        }
    };
    let artifact_match = association_for(
        binding,
        assessment.linked_artifact.as_ref(),
        exact_artifact,
        selected_artifact,
    );
    let matches_reviewed_artifact = artifact_match.is_exact();
    let category = clean_label(&assessment.key.check);
    let mut explanation = format!(
        "Check '{category}' {}.",
        check_result_label(assessment.result)
    );
    explanation.push(' ');
    explanation.push_str(&artifact_match.plain_language());
    if assessment.stale || chronology == DecisionCheckChronology::LaterReportedEdit {
        explanation.push_str(" A later recorded change is not covered by this pass.");
    }
    if assessment.ordering_unknown || chronology == DecisionCheckChronology::UnknownOrdering {
        explanation.push_str(" The check and change order is unknown from recorded times.");
    }
    BriefCheck {
        category,
        result: assessment.result,
        fact: assessment.fact.clone(),
        observed_at_unix_ns: fact_time(&assessment.fact),
        latest: true,
        binding,
        chronology,
        stale: assessment.stale,
        ordering_unknown: assessment.ordering_unknown,
        changes_after: assessment.changes_after.clone(),
        failures_after: Vec::new(),
        revision_verdict: Some(assessment.verdict),
        link_state: Some(assessment.link_state),
        matches_reviewed_artifact,
        artifact_match,
        explanation,
    }
}

fn latest_passing_check(checks: &[BriefCheck]) -> Option<&BriefCheck> {
    checks
        .iter()
        .filter(|check| check.result == CheckResult::Passed)
        .max_by(|left, right| {
            (
                left.observed_at_unix_ns.is_none(),
                left.observed_at_unix_ns.unwrap_or(0),
                left.fact.event_id.as_str(),
                left.fact.revision,
            )
                .cmp(&(
                    right.observed_at_unix_ns.is_none(),
                    right.observed_at_unix_ns.unwrap_or(0),
                    right.fact.event_id.as_str(),
                    right.fact.revision,
                ))
        })
}

fn latest_pass_check_category(checks: &[BriefCheck]) -> Option<String> {
    latest_passing_check(checks).map(|check| check.category.clone())
}

fn change_relation(
    change: &FactRef,
    checks: &[BriefCheck],
    latest_pass: Option<&BriefCheck>,
) -> BriefChangeRelation {
    for check in checks
        .iter()
        .filter(|check| check.result == CheckResult::Passed)
    {
        if check
            .changes_after
            .iter()
            .any(|later| same_fact_identity(later, change))
        {
            return BriefChangeRelation::AfterPassingCheck {
                check_category: Some(check.category.clone()),
            };
        }
    }
    let Some(pass) = latest_pass else {
        return BriefChangeRelation::NoPassingCheck;
    };
    let Some(change_time) = fact_time(change) else {
        return BriefChangeRelation::OrderingUnknown;
    };
    let Some(pass_time) = pass.observed_at_unix_ns else {
        return BriefChangeRelation::OrderingUnknown;
    };
    match change_time.cmp(&pass_time) {
        std::cmp::Ordering::Greater => BriefChangeRelation::AfterPassingCheck {
            check_category: Some(pass.category.clone()),
        },
        std::cmp::Ordering::Less => BriefChangeRelation::BeforePassingCheck {
            check_category: Some(pass.category.clone()),
        },
        std::cmp::Ordering::Equal => BriefChangeRelation::OrderingUnknown,
    }
}

fn change_plain_language(relation: &BriefChangeRelation) -> String {
    match relation {
        BriefChangeRelation::AfterPassingCheck { check_category } => format!(
            "Latest change: a recorded change happened after {} passed; the pass does not cover this change.",
            category_phrase(check_category.as_deref())
        ),
        BriefChangeRelation::BeforePassingCheck { check_category } => format!(
            "Latest change: a recorded change happened before {} passed; the check is recorded after this change.",
            category_phrase(check_category.as_deref())
        ),
        BriefChangeRelation::OrderingUnknown => {
            "Latest change: a recorded change and a passing check cannot be ordered from recorded times."
                .into()
        }
        BriefChangeRelation::NoPassingCheck => {
            "Latest change: a recorded change is present, but no passing check is recorded for this scope."
                .into()
        }
        BriefChangeRelation::ArtifactDiffersFromPassingCheck { check_category } => format!(
            "Latest change: the reviewed artifact differs from the artifact linked to {}; the check does not match the reviewed artifact.",
            category_phrase(check_category.as_deref())
        ),
    }
}

fn select_latest_change(
    change_facts: &[FactRef],
    checks: &[BriefCheck],
    latest_pass: Option<&BriefCheck>,
    exact_artifact: Option<&BriefArtifact>,
    decision_state: Option<DecisionVerificationState>,
) -> Option<BriefChange> {
    let mut latest: Option<BriefChange> = None;
    for fact in change_facts {
        let mut relation = change_relation(fact, checks, latest_pass);
        if decision_state == Some(DecisionVerificationState::UnknownOrdering)
            && matches!(
                relation,
                BriefChangeRelation::AfterPassingCheck { .. }
                    | BriefChangeRelation::BeforePassingCheck { .. }
            )
            && fact_time(fact).is_none()
        {
            relation = BriefChangeRelation::OrderingUnknown;
        }
        let candidate = BriefChange {
            kind: BriefChangeKind::ReportedChange,
            fact: fact.clone(),
            observed_at_unix_ns: fact_time(fact),
            plain_language: change_plain_language(&relation),
            relation,
        };
        if latest
            .as_ref()
            .is_none_or(|current| change_is_newer(&candidate, current))
        {
            latest = Some(candidate);
        }
    }

    if let Some(reviewed) = exact_artifact
        && let Some(pass) = latest_pass
        && let ReviewedArtifactMatch::DifferentRevision {
            linked: Some(linked),
            ..
        } = &pass.artifact_match
    {
        let relation = BriefChangeRelation::ArtifactDiffersFromPassingCheck {
            check_category: Some(pass.category.clone()),
        };
        let plain = format!(
            "Latest change: the reviewed {} differs from the linked {} for {}; the check does not match the reviewed artifact.",
            reviewed.label(),
            linked.label(),
            category_phrase(Some(&pass.category))
        );
        let candidate = BriefChange {
            kind: BriefChangeKind::ArtifactRevision,
            fact: reviewed.fact.clone(),
            observed_at_unix_ns: fact_time(&reviewed.fact),
            relation,
            plain_language: plain,
        };
        if latest
            .as_ref()
            .is_none_or(|current| change_is_newer(&candidate, current))
        {
            latest = Some(candidate);
        }
    }
    latest
}

fn change_is_newer(candidate: &BriefChange, current: &BriefChange) -> bool {
    match (candidate.observed_at_unix_ns, current.observed_at_unix_ns) {
        (Some(left), Some(right)) if left != right => left > right,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        _ => {
            (candidate.fact.event_id.as_str(), candidate.fact.revision)
                > (current.fact.event_id.as_str(), current.fact.revision)
        }
    }
}

fn receipt_later_change_warning(
    receipt: &ReceiptView<'_>,
    latest_pass_time: Option<u64>,
    change_facts: &[FactRef],
) -> Option<String> {
    if !receipt.owner_matched {
        return None;
    }
    let pass_time = latest_pass_time?;
    receipt.sequence.iter().find_map(|entry| {
        if !matches!(entry.kind, "file_edit" | "file_change") {
            return None;
        }
        if entry.observed_at_unix_ns != 0 && entry.observed_at_unix_ns > pass_time
            && !change_facts.iter().any(|fact| {
                fact.event_id == entry.event_id && fact.revision == entry.revision
            })
        {
            Some(format!(
                "Latest change: the review receipt records a later {} after the passing check that is not in the retained check chronology; the pass does not cover that change.",
                if entry.kind == "file_edit" {
                    "edit"
                } else {
                    "change"
                }
            ))
        } else {
            None
        }
    })
}

struct ChronologyBuild {
    entries: Vec<BriefChronologyEntry>,
    truncated: bool,
    matched_sequence_entries: usize,
}

struct ChronologyCandidate {
    kind: BriefChronologyKind,
    fact: FactRef,
    priority: u8,
    plain_language: String,
}

fn insert_chronology(
    map: &mut BTreeMap<FactKey, ChronologyCandidate>,
    kind: BriefChronologyKind,
    fact: &FactRef,
    plain_language: String,
) {
    let key = FactKey::from_fact(fact);
    let priority = kind.priority();
    match map.get(&key) {
        Some(existing) if existing.priority <= priority => {}
        _ => {
            map.insert(
                key,
                ChronologyCandidate {
                    kind,
                    fact: fact.clone(),
                    priority,
                    plain_language,
                },
            );
        }
    }
}

#[allow(clippy::too_many_arguments)] // Exact chronology inputs stay explicit.
fn build_chronology(
    owner: &OutcomeScopeKey,
    verdict: Option<&DecisionVerdict>,
    revision_scope: Option<&ScopedRevisionVerification>,
    reviewed_artifact: &ReviewedArtifactBrief,
    checks: &[BriefCheck],
    change_facts: &[FactRef],
    incidents: &[BriefIncident],
    receipt: &ReceiptView<'_>,
) -> ChronologyBuild {
    let mut map: BTreeMap<FactKey, ChronologyCandidate> = BTreeMap::new();

    if let Some(exact) = &reviewed_artifact.exact {
        insert_chronology(
            &mut map,
            BriefChronologyKind::ArtifactRevision,
            &exact.fact,
            format!("Artifact revision: {}", exact.label()),
        );
    }
    if let Some(artifact) = &reviewed_artifact.selected {
        insert_chronology(
            &mut map,
            BriefChronologyKind::ArtifactRevision,
            &artifact.fact,
            format!("Artifact revision: {}", artifact.label()),
        );
    }
    for check in checks {
        insert_chronology(
            &mut map,
            BriefChronologyKind::Check,
            &check.fact,
            format!(
                "Check '{}' {}.",
                check.category,
                check_result_label(check.result)
            ),
        );
        if let Some(linked) = &check.linked_artifact_for_chronology() {
            insert_chronology(
                &mut map,
                BriefChronologyKind::ArtifactRevision,
                linked,
                "Recorded linked artifact revision.".into(),
            );
        }
        for change in &check.changes_after {
            insert_chronology(
                &mut map,
                BriefChronologyKind::Change,
                change,
                "Recorded change after the passing check.".into(),
            );
        }
        for failure in &check.failures_after {
            insert_chronology(
                &mut map,
                BriefChronologyKind::Failure,
                failure,
                "Recorded later failure.".into(),
            );
        }
    }
    for change in change_facts {
        insert_chronology(
            &mut map,
            BriefChronologyKind::Change,
            change,
            "Recorded change.".into(),
        );
    }
    if let Some(value) = verdict {
        for reference in &value.evidence_refs {
            if !fact_in_owner(&reference.fact, owner) {
                continue;
            }
            let (kind, plain) = match reference.kind {
                EvidenceReferenceKind::Outcome => {
                    (BriefChronologyKind::Lifecycle, "Recorded agent outcome.")
                }
                EvidenceReferenceKind::Check => (BriefChronologyKind::Check, "Recorded check."),
                EvidenceReferenceKind::Change => (BriefChronologyKind::Change, "Recorded change."),
                EvidenceReferenceKind::Failure => {
                    (BriefChronologyKind::Failure, "Recorded failure.")
                }
                EvidenceReferenceKind::ArtifactRevision => (
                    BriefChronologyKind::ArtifactRevision,
                    "Recorded artifact revision.",
                ),
                _ => (BriefChronologyKind::Other, "Recorded context evidence."),
            };
            insert_chronology(&mut map, kind, &reference.fact, plain.into());
        }
    }
    if let Some(scope) = revision_scope {
        for reference in &scope.evidence_refs {
            if !fact_in_owner(&reference.fact, owner) {
                continue;
            }
            let (kind, plain) = match reference.kind {
                EvidenceReferenceKind::Outcome => {
                    (BriefChronologyKind::Lifecycle, "Recorded agent outcome.")
                }
                EvidenceReferenceKind::Check => (BriefChronologyKind::Check, "Recorded check."),
                EvidenceReferenceKind::Change => (BriefChronologyKind::Change, "Recorded change."),
                EvidenceReferenceKind::Failure => {
                    (BriefChronologyKind::Failure, "Recorded failure.")
                }
                EvidenceReferenceKind::ArtifactRevision => (
                    BriefChronologyKind::ArtifactRevision,
                    "Recorded artifact revision.",
                ),
                _ => (BriefChronologyKind::Other, "Recorded context evidence."),
            };
            insert_chronology(&mut map, kind, &reference.fact, plain.into());
        }
    }
    for incident in incidents {
        for attempt in std::iter::once(&incident.original_fact)
            .chain(incident.later_attempts.iter().map(|attempt| &attempt.fact))
        {
            insert_chronology(
                &mut map,
                BriefChronologyKind::Attempt,
                attempt,
                "Recorded attempt.".into(),
            );
        }
    }

    let mut entries: Vec<BriefChronologyEntry> = map
        .into_values()
        .map(|candidate| BriefChronologyEntry {
            kind: candidate.kind,
            observed_at_unix_ns: fact_time(&candidate.fact),
            fact: candidate.fact,
            order_known: false,
            plain_language: candidate.plain_language,
            receipt_summary: None,
        })
        .collect();
    entries.sort_by(|left, right| {
        (
            left.observed_at_unix_ns.is_none(),
            left.observed_at_unix_ns.unwrap_or(0),
            left.kind.priority(),
            left.fact.event_id.as_str(),
            left.fact.revision,
        )
            .cmp(&(
                right.observed_at_unix_ns.is_none(),
                right.observed_at_unix_ns.unwrap_or(0),
                right.kind.priority(),
                right.fact.event_id.as_str(),
                right.fact.revision,
            ))
    });
    let mut truncated = false;
    if entries.len() > MAX_BRIEF_CHRONOLOGY {
        let drop_count = entries.len() - MAX_BRIEF_CHRONOLOGY;
        entries.drain(..drop_count);
        truncated = true;
    }

    let mut matched_sequence_entries = 0_usize;
    if receipt.owner_matched && !receipt.sequence.is_empty() {
        let summaries: BTreeMap<(&str, u32), &RecordedSequenceEntry> = receipt
            .sequence
            .iter()
            .map(|entry| ((entry.event_id.as_str(), entry.revision), entry))
            .collect();
        for entry in &mut entries {
            if let Some(sequence) =
                summaries.get(&(entry.fact.event_id.as_str(), entry.fact.revision))
            {
                matched_sequence_entries += 1;
                let summary = clean_text(&sequence.summary);
                if entry.kind == BriefChronologyKind::Change && !summary.is_empty() {
                    entry.plain_language = format!("Recorded change · {summary}");
                }
                entry.receipt_summary = Some(summary);
            }
        }
    }

    let mut time_counts: BTreeMap<u64, usize> = BTreeMap::new();
    for entry in &entries {
        if let Some(time) = entry.observed_at_unix_ns {
            *time_counts.entry(time).or_default() += 1;
        }
    }
    for entry in &mut entries {
        entry.order_known = entry
            .observed_at_unix_ns
            .is_some_and(|time| time_counts.get(&time) == Some(&1));
    }

    ChronologyBuild {
        entries,
        truncated,
        matched_sequence_entries,
    }
}

impl BriefCheck {
    fn linked_artifact_for_chronology(&self) -> Option<FactRef> {
        match &self.artifact_match {
            ReviewedArtifactMatch::Exact {
                linked: Some(linked),
                ..
            }
            | ReviewedArtifactMatch::DifferentRevision {
                linked: Some(linked),
                ..
            }
            | ReviewedArtifactMatch::TimingOnly {
                linked: Some(linked),
                ..
            } => Some(linked.fact.clone()),
            _ => None,
        }
    }
}

fn conflict_from_kernel(
    contradiction: &CompletionContradiction,
    owner: &OutcomeScopeKey,
) -> BriefConflict {
    let category = contradiction
        .check
        .as_ref()
        .map(|check| clean_label(&check.check));
    let kind = match contradiction.kind {
        CompletionContradictionKind::FailedCheck => BriefConflictKind::FailedCheck,
        CompletionContradictionKind::StaleCheck => BriefConflictKind::StaleCheck,
        CompletionContradictionKind::FailedDelegatedWorker => {
            BriefConflictKind::FailedDelegatedWorker
        }
        CompletionContradictionKind::NoApplicableCheck => BriefConflictKind::NoApplicableCheck,
        CompletionContradictionKind::IntermittentAttempts => {
            BriefConflictKind::IntermittentAttempts
        }
    };
    let plain_language = match contradiction.kind {
        CompletionContradictionKind::FailedCheck => match &category {
            Some(category) => format!(
                "Reported completion conflicts with the failed {}.",
                category_phrase(Some(category))
            ),
            None => "Reported completion conflicts with a failed check.".into(),
        },
        CompletionContradictionKind::StaleCheck => match &category {
            Some(category) => format!(
                "Reported completion conflicts with {} that passed before a later recorded change.",
                category_phrase(Some(category))
            ),
            None => {
                "Reported completion conflicts with a passing check that happened before a later recorded change."
                    .into()
            }
        },
        CompletionContradictionKind::FailedDelegatedWorker => {
            "Reported completion conflicts with a failed delegated worker scope.".into()
        }
        CompletionContradictionKind::NoApplicableCheck => {
            "Reported completion has no applicable check recorded in the complete scope.".into()
        }
        CompletionContradictionKind::IntermittentAttempts => match &category {
            Some(category) => format!(
                "Reported completion follows both failed and passing attempts for {} without a proven linked recovery.",
                category_phrase(Some(category))
            ),
            None => {
                "Reported completion follows both failed and passing attempts without a proven linked recovery."
                    .into()
            }
        },
    };
    BriefConflict {
        kind,
        check_category: category,
        worker_scope: contradiction
            .worker_scope
            .as_ref()
            .filter(|scope| *scope == owner)
            .cloned(),
        facts: contradiction.facts.clone(),
        facts_truncated: contradiction.facts_truncated,
        plain_language,
    }
}

fn push_conflict(conflicts: &mut Vec<BriefConflict>, conflict: BriefConflict) {
    if conflicts.iter().any(|existing| {
        existing.kind == conflict.kind && existing.check_category == conflict.check_category
    }) {
        return;
    }
    conflicts.push(conflict);
}

fn adds_no_checks_conflict(
    completion_claimed: bool,
    checks: &[BriefCheck],
    conflicts: &[BriefConflict],
) -> bool {
    completion_claimed
        && checks.is_empty()
        && !conflicts
            .iter()
            .any(|conflict| conflict.kind == BriefConflictKind::NoApplicableCheck)
}

fn receipt_conflicts(
    receipt: &ReceiptView<'_>,
    revision_verdict: Option<RevisionVerdict>,
    selected_artifact: Option<&BriefArtifact>,
) -> (Option<String>, Option<String>) {
    let mut verdict_conflict = None;
    if receipt.matched_scope
        && let Some(receipt_verdict) = receipt.verdict
    {
        let kernel_verdict = revision_verdict.map(RevisionVerdict::as_str);
        if kernel_verdict != Some(receipt_verdict) {
            let message = if receipt_verdict == "passed_for_recorded_revision" {
                "The review receipt claims the recorded revision passed, but the retained kernel facts do not establish an exact recorded-revision pass; treat these as conflicting completion claims."
                    .into()
            } else {
                format!(
                    "The review receipt reports verdict '{receipt_verdict}' while the retained kernel facts report '{}'; treat these as conflicting completion claims.",
                    kernel_verdict.unwrap_or("no exact revision verdict")
                )
            };
            verdict_conflict = Some(message);
        }
    }
    let mut artifact_conflict = None;
    if receipt.matched_scope {
        match (receipt.selected_artifact, selected_artifact) {
            (Some(presented), Some(kernel)) => {
                if presented.artifact_kind != kernel.artifact_kind
                    || presented.revision_state != kernel.revision_state
                    || presented.revision != kernel.revision
                    || presented.origin != kernel.origin_label()
                {
                    artifact_conflict = Some(
                        "The review receipt shows a different reviewed artifact than the retained kernel facts; treat the artifact claims as conflicting."
                            .into(),
                    );
                }
            }
            (Some(_), None) => {
                artifact_conflict = Some(
                    "The review receipt shows a reviewed artifact, but the retained kernel facts select none for this exact scope; treat the artifact claims as conflicting."
                        .into(),
                );
            }
            (None, Some(_)) => {
                artifact_conflict = Some(
                    "The retained kernel facts select a reviewed artifact, but the review receipt shows none; treat the artifact claims as conflicting."
                        .into(),
                );
            }
            (None, None) => {}
        }
    }
    (verdict_conflict, artifact_conflict)
}

#[allow(clippy::too_many_arguments)] // Exact coverage inputs stay explicit.
fn build_coverage(
    page_truncated: bool,
    verdict: Option<&DecisionVerdict>,
    revision_scope: Option<&ScopedRevisionVerification>,
    incidents: &DecisionIncidentReduction,
    receipt: &ReceiptView<'_>,
    checks_truncated: bool,
    chronology_truncated: bool,
    conflicts_truncated: bool,
    incidents_truncated_by_bound: bool,
) -> BriefCoverage {
    let verdict_partial = verdict.is_some_and(|value| value.coverage.is_partial());
    let revision_partial = revision_scope.is_some_and(|scope| scope.coverage.is_partial());
    let incidents_partial =
        incidents.coverage.is_partial() || incidents.page_truncated || incidents_truncated_by_bound;
    let receipt_historical = receipt.owner_matched && receipt.historical;
    let receipt_page_truncated = receipt.owner_matched && receipt.page_truncated;
    let receipt_partial = receipt.matched_scope && receipt.coverage_complete == Some(false);
    let mut reasons: Vec<&'static str> = Vec::new();
    let mut push_reason = |reason: &'static str| {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    };
    if page_truncated {
        push_reason("page_truncated");
    }
    if let Some(value) = verdict {
        let coverage: &DecisionCoverage = &value.coverage;
        if coverage.page_truncated {
            push_reason("verdict_page_truncated");
        }
        if coverage.summary_incomplete {
            push_reason("summary_incomplete");
        }
        if coverage.checks_truncated {
            push_reason("checks_truncated");
        }
        if coverage.changes_truncated {
            push_reason("changes_truncated");
        }
        if coverage.revision_coverage_partial {
            push_reason("revision_coverage_partial");
        }
        if coverage
            .checks_capture
            .is_some_and(|state| state != CaptureState::Captured)
        {
            push_reason("checks_capture_incomplete");
        }
        if coverage.evidence_refs_truncated {
            push_reason("evidence_refs_truncated");
        }
    }
    if let Some(scope) = revision_scope {
        for gap in &scope.coverage.reasons {
            push_reason(gap_label(*gap));
        }
    }
    if incidents_partial {
        push_reason("incident_coverage_partial");
    }
    if receipt_historical {
        push_reason("receipt_historical");
    }
    if receipt_page_truncated {
        push_reason("receipt_page_truncated");
    }
    if receipt_partial {
        push_reason("receipt_revision_coverage_partial");
    }
    if checks_truncated {
        push_reason("brief_checks_truncated");
    }
    if chronology_truncated {
        push_reason("brief_chronology_truncated");
    }
    if conflicts_truncated {
        push_reason("brief_conflicts_truncated");
    }
    let partial = page_truncated
        || verdict_partial
        || revision_partial
        || incidents_partial
        || receipt_historical
        || receipt_page_truncated
        || receipt_partial
        || checks_truncated
        || chronology_truncated
        || conflicts_truncated;
    BriefCoverage {
        complete: !partial,
        partial,
        page_truncated,
        verdict_partial,
        revision_partial,
        incidents_partial,
        receipt_historical,
        receipt_page_truncated,
        receipt_partial,
        checks_truncated,
        chronology_truncated,
        conflicts_truncated,
        reasons,
    }
}

#[allow(clippy::too_many_arguments)]
fn select_missing_cause(
    status: CompletionBriefStatus,
    ordering_unknown: bool,
    lifecycle: &BriefLifecycle,
    lifecycle_failed: bool,
    checks_unsupported: bool,
    partial: bool,
    no_checks_status: bool,
    checks: &[BriefCheck],
    exact_artifact: Option<&BriefArtifact>,
    selected_artifact: Option<&BriefArtifact>,
    has_revision_scope: bool,
    has_receipt_conflict: bool,
    latest_change: &Option<BriefChange>,
    receipt_later_change_warning: &Option<String>,
    any_latest_failed: bool,
    latest_failed_category: &Option<String>,
) -> Option<BriefCause> {
    if status == CompletionBriefStatus::NoEvidence {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::NoEvidence,
            explanation: "No retained evidence was supplied for this exact owner scope.".into(),
        });
    }
    if ordering_unknown {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::OrderingUnknown,
            explanation: "Recorded times are missing or tied, so the check and change cannot be placed in order.".into(),
        });
    }
    if receipt_later_change_warning.is_some() {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::LaterChangeAfterPass,
            explanation: "The review receipt records a change after the passing check that is not in the retained check chronology; the pass does not cover that change.".into(),
        });
    }
    let artifact_differs = latest_change.as_ref().is_some_and(|change| {
        matches!(
            change.relation,
            BriefChangeRelation::ArtifactDiffersFromPassingCheck { .. }
        )
    });
    if latest_change.as_ref().is_some_and(|change| {
        matches!(
            change.relation,
            BriefChangeRelation::AfterPassingCheck { .. }
        )
    }) || (status == CompletionBriefStatus::LaterChangeWarning && !artifact_differs)
    {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::LaterChangeAfterPass,
            explanation: "A recorded change happened after the passing check; the pass does not cover the latest change.".into(),
        });
    }
    if lifecycle_failed {
        return lifecycle
            .missing_cause_explanation
            .as_ref()
            .map(|explanation| BriefCause {
                kind: BriefMissingCauseKind::LifecycleFailureCauseMissing,
                explanation: explanation.clone(),
            });
    }
    if checks_unsupported {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::ChecksUnsupported,
            explanation: "Check results are not captured for this exact source or scope.".into(),
        });
    }
    if partial {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::PartialCapture,
            explanation: "Evidence coverage is partial or truncated, so missing checks or changes are not established.".into(),
        });
    }
    if no_checks_status {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::NoRecordedCheck,
            explanation: "A complete view of this exact scope has no recorded applicable check."
                .into(),
        });
    }
    if has_receipt_conflict {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::ReceiptConflict,
            explanation:
                "The review receipt disagrees with the retained kernel facts about the recorded-revision verdict."
                    .into(),
        });
    }
    if status == CompletionBriefStatus::RecordedRevisionPass {
        return None;
    }

    let latest_checks: Vec<&BriefCheck> = checks
        .iter()
        .filter(|check| check.latest)
        .collect::<Vec<_>>();
    let inspect_checks: Vec<&BriefCheck> = if latest_checks.is_empty() {
        checks.iter().collect()
    } else {
        latest_checks
    };
    if inspect_checks
        .iter()
        .any(|check| check.binding == DecisionArtifactBinding::Conflicting)
    {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::LinkConflicting,
            explanation:
                "The recorded artifact link is conflicting or not exact, so no exact artifact match is established."
                    .into(),
        });
    }
    if inspect_checks
        .iter()
        .any(|check| check.binding == DecisionArtifactBinding::TimingOnly)
    {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::TimingOnly,
            explanation:
                "No recorded link ties the check to the reviewed artifact; only timing within this scope is known."
                    .into(),
        });
    }
    if inspect_checks
        .iter()
        .any(|check| check.binding == DecisionArtifactBinding::OtherRevision)
    {
        if exact_artifact.is_none() {
            return Some(BriefCause {
                kind: BriefMissingCauseKind::ArtifactRevisionNotExact,
                explanation:
                    "The selected artifact revision is not an exact recorded token, so it cannot match the check."
                        .into(),
            });
        }
        return Some(BriefCause {
            kind: BriefMissingCauseKind::LinkedDifferentRevision,
            explanation:
                "The check is linked to a different artifact revision than the reviewed artifact."
                    .into(),
        });
    }
    if exact_artifact.is_none() {
        if selected_artifact.is_some() {
            return Some(BriefCause {
                kind: BriefMissingCauseKind::ArtifactRevisionNotExact,
                explanation:
                    "The selected artifact revision is not an exact recorded token, so it cannot match the check."
                        .into(),
            });
        }
        if !has_revision_scope {
            return Some(BriefCause {
                kind: BriefMissingCauseKind::NoRevisionFacts,
                explanation: "No revision verification facts were supplied for this exact scope."
                    .into(),
            });
        }
        return Some(BriefCause {
            kind: BriefMissingCauseKind::NoRecordedArtifact,
            explanation: "No recorded artifact revision is selected for this exact scope.".into(),
        });
    }
    if inspect_checks
        .iter()
        .any(|check| check.binding == DecisionArtifactBinding::Absent)
    {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::LinkMissing,
            explanation:
                "No recorded artifact link or usable timing connects the check to the reviewed artifact."
                    .into(),
        });
    }
    if inspect_checks
        .iter()
        .any(|check| check.result == CheckResult::Unknown)
    {
        return Some(BriefCause {
            kind: BriefMissingCauseKind::ResultUnknown,
            explanation: "A recorded check has an unknown result; it is not a pass or a failure."
                .into(),
        });
    }
    if any_latest_failed || latest_failed_category.is_some() {
        return None;
    }
    Some(BriefCause {
        kind: BriefMissingCauseKind::LinkMissing,
        explanation: "No exact source-recorded artifact link proves the check ran against the reviewed artifact."
            .into(),
    })
}

fn select_next_step(
    status: CompletionBriefStatus,
    latest_failed_category: &Option<String>,
    checks: &[BriefCheck],
    latest_change: &Option<BriefChange>,
    receipt_later_change_warning: &Option<String>,
    missing_cause: Option<&BriefCause>,
    has_receipt_conflict: bool,
) -> BriefNextStep {
    if has_receipt_conflict
        && !matches!(
            status,
            CompletionBriefStatus::Failed | CompletionBriefStatus::LaterChangeWarning
        )
    {
        return BriefNextStep {
            kind: BriefNextStepKind::ResolveConflictingClaims,
            text: "Reconcile the conflicting completion claims before relying on this evidence."
                .into(),
        };
    }
    let stale_category = latest_change
        .as_ref()
        .and_then(|change| match &change.relation {
            BriefChangeRelation::AfterPassingCheck { check_category }
            | BriefChangeRelation::ArtifactDiffersFromPassingCheck { check_category } => {
                check_category.clone()
            }
            _ => None,
        })
        .or_else(|| {
            checks
                .iter()
                .find(|check| check.latest && check.stale)
                .map(|check| check.category.clone())
        });
    let kind_and_text = match status {
        CompletionBriefStatus::NoEvidence => (
            BriefNextStepKind::LoadExactOwnerEvidence,
            "Load retained evidence for this exact owner scope before relying on completion.".into(),
        ),
        CompletionBriefStatus::Failed => {
            if let Some(category) = latest_failed_category {
                (
                    BriefNextStepKind::InspectFailedCheck,
                    format!(
                        "Inspect and address the failed {} before relying on completion.",
                        category_phrase(Some(category))
                    ),
                )
            } else {
                (
                    BriefNextStepKind::InspectRecordedFailure,
                    "Inspect the unresolved recorded failure and its cause before relying on completion."
                        .into(),
                )
            }
        }
        CompletionBriefStatus::LaterChangeWarning => {
            if let Some(warning) = receipt_later_change_warning {
                let _ = warning;
            }
            (
                BriefNextStepKind::ReRunAfterLatestChange,
                if let Some(category) = &stale_category {
                    format!(
                        "Review the latest recorded change and re-run {} against it before relying on the earlier pass.",
                        category_phrase(Some(category))
                    )
                } else {
                    "Review the latest recorded change and re-run the applicable check against it before relying on the earlier pass."
                        .into()
                },
            )
        }
        CompletionBriefStatus::UnknownOrdering => (
            BriefNextStepKind::EstablishOrdering,
            "Record the check and change with distinct recorded times, then re-run the check after the latest change."
                .into(),
        ),
        CompletionBriefStatus::ChecksUnsupported => (
            BriefNextStepKind::InspectUnsupportedChecks,
            "Use a source that records check results and record an applicable check for this change."
                .into(),
        ),
        CompletionBriefStatus::PartialCapture => (
            BriefNextStepKind::ReloadPartialEvidence,
            "Load the remaining evidence for this exact scope before relying on completion.".into(),
        ),
        CompletionBriefStatus::NoApplicableCheck => (
            BriefNextStepKind::RecordApplicableCheck,
            "Choose and record an applicable check for this change before relying on completion."
                .into(),
        ),
        CompletionBriefStatus::ConflictingClaims => (
            BriefNextStepKind::ResolveConflictingClaims,
            "Reconcile the conflicting completion claims before relying on this evidence.".into(),
        ),
        CompletionBriefStatus::Unverified => match missing_cause.map(|cause| cause.kind) {
            Some(BriefMissingCauseKind::TimingOnly) => (
                BriefNextStepKind::LinkCheckToReviewedArtifact,
                "Link the check to the reviewed artifact revision or re-run it on that revision; timing alone is not an artifact match."
                    .into(),
            ),
            Some(BriefMissingCauseKind::NoRecordedArtifact)
            | Some(BriefMissingCauseKind::ArtifactRevisionNotExact)
            | Some(BriefMissingCauseKind::NoRevisionFacts) => (
                BriefNextStepKind::LinkCheckToReviewedArtifact,
                "Record the exact reviewed artifact revision and link the check to it before relying on completion."
                    .into(),
            ),
            Some(BriefMissingCauseKind::LinkConflicting)
            | Some(BriefMissingCauseKind::LinkMissing)
            | Some(BriefMissingCauseKind::LinkedDifferentRevision) => (
                BriefNextStepKind::LinkCheckToReviewedArtifact,
                "Record an exact source link from the check to the reviewed artifact revision before relying on the pass."
                    .into(),
            ),
            Some(BriefMissingCauseKind::ResultUnknown) => (
                BriefNextStepKind::EstablishOrdering,
                "Record the missing check result or re-run the check before relying on completion."
                    .into(),
            ),
            _ => (
                BriefNextStepKind::LinkCheckToReviewedArtifact,
                "Record an exact source link from the check to the reviewed artifact revision before relying on the pass."
                    .into(),
            ),
        },
        CompletionBriefStatus::RecordedRevisionPass => (
            BriefNextStepKind::ReviewRecordedRevisionEvidence,
            "Review the retained evidence for the recorded revision; re-run checks if you need to verify the present checkout."
                .into(),
        ),
    };
    BriefNextStep {
        kind: kind_and_text.0,
        text: kind_and_text.1,
    }
}

fn default_mismatch_summary(
    status: CompletionBriefStatus,
    missing_cause: Option<&BriefCause>,
    latest_failed_category: &Option<String>,
    lifecycle: &BriefLifecycle,
) -> String {
    if let Some(failed) = latest_failed_category {
        return format!(
            "The latest recorded {} failed, so completion is not supported.",
            category_phrase(Some(failed))
        );
    }
    if let Some(cause) = missing_cause {
        return cause.explanation.clone();
    }
    match status {
        CompletionBriefStatus::NoEvidence => {
            "No retained evidence exists for this exact owner, so completion cannot be shown."
                .into()
        }
        CompletionBriefStatus::Failed => format!(
            "The recorded agent outcome is {}, so completion is not supported.",
            lifecycle
                .state
                .map(outcome_state_label)
                .unwrap_or("unknown")
        ),
        CompletionBriefStatus::LaterChangeWarning => {
            "The later recorded change is not covered by the passing check.".into()
        }
        CompletionBriefStatus::UnknownOrdering => {
            "The recorded times are missing or tied, so the check cannot be shown to cover the latest change."
                .into()
        }
        CompletionBriefStatus::ChecksUnsupported => {
            "Check results are not captured, so completion is not supported.".into()
        }
        CompletionBriefStatus::PartialCapture => {
            "Evidence coverage is partial, so absence of a failure is not proof of completion."
                .into()
        }
        CompletionBriefStatus::NoApplicableCheck => {
            "No applicable check was recorded for this exact scope, so completion is not supported."
                .into()
        }
        CompletionBriefStatus::ConflictingClaims => {
            "Conflicting completion claims are present, so completion is not established.".into()
        }
        CompletionBriefStatus::RecordedRevisionPass | CompletionBriefStatus::Unverified => {
            "The retained evidence does not show an exact match between the reviewed artifact and the check."
                .into()
        }
    }
}

fn build_headline(
    status: CompletionBriefStatus,
    latest_change: &Option<BriefChange>,
    receipt_later_change_warning: &Option<String>,
    latest_failed_category: &Option<String>,
    latest_pass_category: &Option<String>,
    lifecycle: &BriefLifecycle,
    checks: &[BriefCheck],
) -> String {
    if let Some(change) = latest_change {
        return change.plain_language.clone();
    }
    if let Some(warning) = receipt_later_change_warning {
        return warning.clone();
    }
    match status {
        CompletionBriefStatus::NoEvidence => {
            "No retained evidence was recorded for this exact owner scope.".into()
        }
        CompletionBriefStatus::Failed => {
            if let Some(category) = latest_failed_category {
                format!(
                    "Latest recorded {} failed; completion is not supported.",
                    category_phrase(Some(category))
                )
            } else if matches!(
                lifecycle.state,
                Some(OutcomeState::Failed | OutcomeState::Interrupted)
            ) {
                format!(
                    "Latest recorded agent outcome is {}; completion is not supported.",
                    lifecycle
                        .state
                        .map(outcome_state_label)
                        .unwrap_or("failed")
                )
            } else {
                "An unresolved recorded failure remains; completion is not supported.".into()
            }
        }
        CompletionBriefStatus::LaterChangeWarning => {
            "Latest change: a later recorded change is not covered by the passing check."
                .into()
        }
        CompletionBriefStatus::UnknownOrdering => {
            "Latest recorded check cannot be ordered against the recorded change; the pass is not established."
                .into()
        }
        CompletionBriefStatus::ChecksUnsupported => {
            "Check results are not captured for this exact scope.".into()
        }
        CompletionBriefStatus::PartialCapture => {
            "Evidence coverage for this exact scope is partial; completion is not established."
                .into()
        }
        CompletionBriefStatus::NoApplicableCheck => {
            "No applicable check was recorded for this exact scope.".into()
        }
        CompletionBriefStatus::ConflictingClaims => {
            "Conflicting completion claims are present; completion is not established.".into()
        }
        CompletionBriefStatus::Unverified => {
            let timing_only = checks.iter().any(|check| {
                check.latest && matches!(check.artifact_match, ReviewedArtifactMatch::TimingOnly { .. })
            });
            if timing_only
                && let Some(category) = latest_pass_category
            {
                format!(
                    "Only timing is known for {}; no exact reviewed artifact match is recorded.",
                    category_phrase(Some(category))
                )
            } else {
                "The retained evidence does not establish an exact check result for the reviewed artifact.".into()
            }
        }
        CompletionBriefStatus::RecordedRevisionPass => {
            if let Some(category) = latest_pass_category {
                format!(
                    "Recorded {} passed for the reviewed artifact revision; this covers retained evidence only.",
                    category_phrase(Some(category))
                )
            } else {
                "Recorded check passed for the reviewed artifact revision; this covers retained evidence only."
                    .into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::artifact_revision::{
        ArtifactRevisionLink, ArtifactRevisionObservation, ArtifactRevisionValue,
        ObservationArtifactRevisionOrigin,
    };
    use agenturm_kernel::decision_incidents::reduce_decision_incidents;
    use agenturm_kernel::work_summary::{
        ActionResult, ActionSummary, ChangeEvidence, PendingRequestReason, PendingRequestSummary,
        ReportedChangeFact, ReportedChangesSummary, SourceSessionKey,
        WORK_SUMMARY_CONTRACT_VERSION, WorkSummaryScope,
    };
    use agenturm_kernel::{ExtensionId, FileEdit, ObservationIdentity, ObservationKind};

    const SOURCE: &str = "harness.synthetic-brief";
    const OTHER_SOURCE: &str = "harness.synthetic-brief-other";
    const SESSION: &str = "brief-session";
    const TURN: &str = "brief-turn";
    const WORKER: &str = "brief-worker";
    const OTHER_WORKER: &str = "brief-other-worker";
    const OTHER_TURN: &str = "brief-other-turn";
    const SNAPSHOT: u64 = 9;

    fn scope(
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: Option<&str>,
    ) -> OutcomeScopeKey {
        OutcomeScopeKey {
            source_id: ExtensionId::parse(source).unwrap(),
            session_id: session.into(),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
        }
    }

    fn default_scope() -> OutcomeScopeKey {
        scope(SOURCE, SESSION, Some(WORKER), Some(TURN))
    }

    fn op_for(event_id: &str) -> String {
        format!("op-{event_id}")
    }

    fn base(event_id: &str, at: u64, kind: ObservationKind) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.worker_id = Some(WORKER.into());
        identity.turn_id = Some(TURN.into());
        Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind,
        }
    }

    fn with_scope(
        mut row: Observation,
        source: &str,
        session: &str,
        worker: Option<&str>,
        turn: Option<&str>,
    ) -> Observation {
        row.harness_id = ExtensionId::parse(source).unwrap();
        row.identity.session_id = Some(session.into());
        row.identity.worker_id = worker.map(str::to_owned);
        row.identity.turn_id = turn.map(str::to_owned);
        row
    }

    fn check(event_id: &str, at: u64, category: &str, result: &str) -> Observation {
        let mut row = base(
            event_id,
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
            at,
            ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        )
    }

    fn known_token(index: usize) -> String {
        format!("sha256:{:064x}", index)
    }

    fn artifact_obs(
        event_id: &str,
        at: u64,
        kind: &str,
        revision: ArtifactRevisionValue,
        origin: ObservationArtifactRevisionOrigin,
        linked_event: Option<&str>,
    ) -> Observation {
        let linked_fact = linked_event.map(|target| ArtifactRevisionLink {
            event_id: target.into(),
            revision: 0,
            operation_id: Some(op_for(target)),
        });
        base(
            event_id,
            at,
            ObservationKind::ArtifactRevision(ArtifactRevisionObservation {
                artifact_kind: kind.into(),
                revision,
                origin,
                linked_fact,
            }),
        )
    }

    fn new_summary(owner: &OutcomeScopeKey) -> WorkSummary {
        let turn_worker = (owner.worker_id.is_some() || owner.turn_id.is_some()).then(|| {
            agenturm_kernel::work_summary::TurnWorkerKey {
                worker_id: owner.worker_id.clone(),
                turn_id: owner.turn_id.clone(),
            }
        });
        WorkSummary {
            contract_version: WORK_SUMMARY_CONTRACT_VERSION,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: owner.source_id.clone(),
                    session_id: owner.session_id.clone(),
                },
                turn_worker,
                snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
            },
            task: SummaryValue::Unknown,
            source_session: agenturm_kernel::work_summary::SourceSessionSummary {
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
            evidence_coverage: agenturm_kernel::work_summary::EvidenceCoverage {
                state: agenturm_kernel::work_summary::CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: Some(4),
                receipt_sequence: Some(4),
                snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
                reasons: Vec::new(),
            },
        }
    }

    fn set_reported_changes(summary: &mut WorkSummary, records: Vec<ReportedChangeFact>) {
        summary.reported_changes = SummaryValue::Known(ReportedChangesSummary {
            records_total: SummaryValue::Known(records.len() as u64),
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            reported_targets: SummaryValue::Unknown,
            records,
            records_truncated: false,
        });
    }

    fn change_record(fact: FactRef) -> ReportedChangeFact {
        ReportedChangeFact {
            evidence: ChangeEvidence::ReportedEdit,
            added: SummaryValue::Unknown,
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            files: SummaryValue::Unknown,
            fact,
        }
    }

    fn receipt_for(rows: &[Observation], owner: &OutcomeScopeKey) -> ReceiptRevisionPresentation {
        crate::review_receipt::revision::receipt_presentation(
            rows,
            crate::review_receipt::revision::ScopeFilter {
                source_id: owner.source_id.as_str(),
                session_id: &owner.session_id,
                worker_id: owner.worker_id.as_deref(),
                turn_id: owner.turn_id.as_deref(),
            },
            Some(ReadSnapshot::from(SNAPSHOT)),
            false,
            false,
        )
    }

    fn assert_plain_language_has_no_reference_ids(text: &str, event_ids: &[&str]) {
        for event_id in event_ids {
            assert!(
                !text.contains(event_id),
                "plain-language text should not require reference id {event_id}: {text}"
            );
        }
        assert!(
            !text.contains("op-"),
            "plain-language text should not include operation ids: {text}"
        );
    }

    #[test]
    fn fail_pass_edit_recovers_one_linked_attempt_and_warns_later_change() {
        let rows = vec![
            artifact_obs(
                "artifact-a",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(1)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("pass-check"),
            ),
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            edit("late-edit", 300),
            lifecycle("complete", 400, "completed"),
        ];
        let owner = default_scope();
        let receipt = receipt_for(&rows, &owner);
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            Some(&receipt),
            false,
        );

        assert_eq!(brief.status, CompletionBriefStatus::LaterChangeWarning);
        assert!(!brief.is_clean_recorded_pass());
        assert!(!brief.current_worktree_verified());
        assert_eq!(brief.incidents.len(), 1);
        assert_eq!(brief.incidents[0].state, IncidentState::Unresolved);
        assert_eq!(
            brief.incidents[0].blocker,
            Some(RecoveryBlocker::LaterChange)
        );
        assert!(brief.recovered_attempts.is_empty());
        assert_eq!(
            brief.verification.decision_state,
            Some(DecisionVerificationState::LaterReportedEdit)
        );
        assert_eq!(
            brief.verification.revision_verdict,
            Some(RevisionVerdict::PassedBeforeLaterChange)
        );
        let latest_change = brief.latest_change.as_ref().expect("latest change");
        assert_eq!(latest_change.kind, BriefChangeKind::ReportedChange);
        assert!(matches!(
            latest_change.relation,
            BriefChangeRelation::AfterPassingCheck { .. }
        ));
        assert!(brief.headline.starts_with("Latest change:"));
        assert!(brief.headline.contains("after check 'test' passed"));
        assert!(brief.unresolved_contradiction.is_some());
        assert!(brief.conflicts.iter().any(|conflict| matches!(
            conflict.kind,
            BriefConflictKind::StaleCheck | BriefConflictKind::LaterChangeAfterPass
        )));
        assert_eq!(
            brief.next_step.kind,
            BriefNextStepKind::ReRunAfterLatestChange
        );
        let mismatch = brief.mismatch_summary.as_deref().expect("mismatch");
        assert!(mismatch.contains("later") || mismatch.contains("not covered"));
        assert_plain_language_has_no_reference_ids(
            &brief.headline,
            &[
                "artifact-a",
                "fail-check",
                "pass-check",
                "late-edit",
                "complete",
            ],
        );
        assert_plain_language_has_no_reference_ids(
            mismatch,
            &[
                "artifact-a",
                "fail-check",
                "pass-check",
                "late-edit",
                "complete",
            ],
        );
        assert_plain_language_has_no_reference_ids(
            &brief.next_step.text,
            &[
                "artifact-a",
                "fail-check",
                "pass-check",
                "late-edit",
                "complete",
            ],
        );
        // Exact chronology links the exact facts in recorded order.
        let order: Vec<&str> = brief
            .chronology
            .iter()
            .map(|entry| entry.fact.event_id.as_str())
            .collect();
        assert_eq!(
            order,
            vec![
                "artifact-a",
                "fail-check",
                "pass-check",
                "late-edit",
                "complete"
            ]
        );
        assert!(brief.chronology_order_known);
        assert!(
            brief
                .chronology
                .iter()
                .all(|entry| entry.fact.source_id.as_str() == SOURCE
                    && entry.fact.session_id.as_deref() == Some(SESSION))
        );
    }

    #[test]
    fn conflicting_completion_claims_and_receipt_conflict_never_green() {
        let failed_rows = vec![
            check("failed-check", 100, "test", "failed"),
            lifecycle("complete", 200, "completed"),
        ];
        let owner = default_scope();
        let brief = reduce_completion_brief(
            &failed_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::Failed);
        assert!(!brief.is_clean_recorded_pass());
        assert!(
            brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::FailedCheck)
        );
        assert!(brief.unresolved_contradiction.is_some());
        assert_eq!(brief.next_step.kind, BriefNextStepKind::InspectFailedCheck);
        let mismatch = brief.mismatch_summary.as_deref().expect("mismatch");
        assert!(mismatch.contains("failed"));
        assert_plain_language_has_no_reference_ids(&brief.headline, &["failed-check", "complete"]);
        assert_plain_language_has_no_reference_ids(mismatch, &["failed-check", "complete"]);

        // A receipt claiming an exact pass while kernel facts have no exact
        // artifact link is a conflicting completion claim.
        let receipt_rows = vec![
            artifact_obs(
                "receipt-artifact",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(2)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("receipt-pass"),
            ),
            check("receipt-pass", 200, "test", "passed"),
            lifecycle("receipt-complete", 250, "completed"),
        ];
        let receipt = receipt_for(&receipt_rows, &owner);
        let kernel_rows = vec![
            check("kernel-pass", 200, "test", "passed"),
            lifecycle("kernel-complete", 250, "completed"),
        ];
        let conflict_brief = reduce_completion_brief(
            &kernel_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            Some(&receipt),
            false,
        );
        assert!(!conflict_brief.is_clean_recorded_pass());
        assert!(
            conflict_brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::ReceiptClaimConflict)
        );
        assert!(!conflict_brief.receipt.agrees_with_kernel.unwrap_or(true));
        let receipt_mismatch = conflict_brief
            .mismatch_summary
            .as_deref()
            .expect("receipt mismatch");
        assert!(receipt_mismatch.contains("receipt") || receipt_mismatch.contains("conflicting"));
        assert_eq!(
            conflict_brief.next_step.kind,
            BriefNextStepKind::ResolveConflictingClaims
        );
        assert_plain_language_has_no_reference_ids(
            receipt_mismatch,
            &[
                "receipt-pass",
                "receipt-complete",
                "kernel-pass",
                "kernel-complete",
            ],
        );
    }

    #[test]
    fn missing_ordering_and_tie_are_explicit_and_never_green() {
        let owner = default_scope();
        // Missing check timestamp.
        let missing_rows = vec![
            edit("edit-after", 100),
            check("undated-pass", 0, "test", "passed"),
            lifecycle("complete", 200, "completed"),
        ];
        let mut summary = new_summary(&owner);
        let edit_fact =
            FactRef::from_observation(&missing_rows[0], Some(ReadSnapshot::from(SNAPSHOT)));
        set_reported_changes(&mut summary, vec![change_record(edit_fact)]);
        let brief = reduce_completion_brief(
            &missing_rows,
            &[summary],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::UnknownOrdering);
        assert!(!brief.is_clean_recorded_pass());
        assert!(!brief.chronology_order_known);
        assert!(
            brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::MissingOrdering)
        );
        assert_eq!(
            brief.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::OrderingUnknown)
        );
        let cause = brief.missing_cause.as_ref().unwrap();
        assert!(cause.explanation.contains("missing") || cause.explanation.contains("tied"));
        assert_eq!(brief.next_step.kind, BriefNextStepKind::EstablishOrdering);
        let mismatch = brief.mismatch_summary.as_deref().expect("mismatch");
        assert!(
            mismatch.contains("missing")
                || mismatch.contains("tied")
                || mismatch.contains("ordered")
        );
        assert_plain_language_has_no_reference_ids(
            mismatch,
            &["edit-after", "undated-pass", "complete"],
        );

        // Tied check and change timestamps.
        let tied_rows = vec![
            check("tied-pass", 200, "test", "passed"),
            edit("tied-edit", 200),
            lifecycle("tied-complete", 300, "completed"),
        ];
        let mut tied_summary = new_summary(&owner);
        let tied_edit_fact =
            FactRef::from_observation(&tied_rows[1], Some(ReadSnapshot::from(SNAPSHOT)));
        set_reported_changes(&mut tied_summary, vec![change_record(tied_edit_fact)]);
        let tied = reduce_completion_brief(
            &tied_rows,
            &[tied_summary],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(tied.status, CompletionBriefStatus::UnknownOrdering);
        assert!(!tied.is_clean_recorded_pass());
        assert!(!tied.chronology_order_known);
        assert_eq!(tied.next_step.kind, BriefNextStepKind::EstablishOrdering);
        assert_eq!(
            tied.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::OrderingUnknown)
        );
        let overview = tied.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::StaleChecks);
        assert_eq!(
            overview.rows[0].value,
            "Check 'test' and a recorded change cannot be ordered; the pass is not established."
        );
        assert!(
            overview.rows.iter().all(|row| row.label != "Next action"),
            "{:?}",
            overview.rows
        );
        assert_no_checklist_rows(&overview);
    }

    #[test]
    fn unrelated_checks_and_sibling_scopes_do_not_validate_or_recover() {
        let owner = default_scope();
        let rows = vec![
            check("owner-fail", 100, "test", "failed"),
            // Unrelated passing check for a sibling worker must not recover or
            // appear in the owner brief.
            with_scope(
                check("sibling-worker-pass", 200, "test", "passed"),
                SOURCE,
                SESSION,
                Some(OTHER_WORKER),
                Some(TURN),
            ),
            // Unrelated passing check in another turn must not validate owner.
            with_scope(
                check("sibling-turn-pass", 210, "test", "passed"),
                SOURCE,
                SESSION,
                Some(WORKER),
                Some(OTHER_TURN),
            ),
            // Same owner but unrelated category must not recover the failure.
            check("other-category-pass", 220, "lint", "passed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert!(!brief.is_clean_recorded_pass());
        assert_eq!(brief.status, CompletionBriefStatus::Failed);
        assert!(brief.incidents.len() == 1);
        assert_eq!(brief.incidents[0].state, IncidentState::Unresolved);
        assert!(brief.recovered_attempts.is_empty());
        assert!(
            brief
                .checks
                .iter()
                .all(|check| check.fact.event_id != "sibling-worker-pass")
        );
        assert!(
            brief
                .checks
                .iter()
                .all(|check| check.fact.event_id != "sibling-turn-pass")
        );
        assert!(brief.recovered_attempts.iter().all(|recovery| {
            recovery.attempt.fact.event_id != "sibling-worker-pass"
                && recovery.attempt.fact.event_id != "sibling-turn-pass"
        }));
        assert!(
            brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::FailedCheck)
        );
        assert!(brief.mismatch_summary.is_some());
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(
            overview.rows[0].value,
            "Check test failed. Recovery unknown."
        );
        assert!(
            overview
                .rows
                .iter()
                .all(|row| !row.value.contains("recovered") && !row.value.contains("verified")),
            "{:?}",
            overview.rows
        );
        assert_no_checklist_rows(&overview);

        // Owner with only unrelated sibling evidence has no evidence and no
        // invented checks or green result.
        let empty_owner = scope(OTHER_SOURCE, "empty-session", Some(WORKER), Some(TURN));
        let empty_brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &empty_owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(empty_brief.status, CompletionBriefStatus::NoEvidence);
        assert!(empty_brief.checks.is_empty());
        assert!(empty_brief.recovered_attempts.is_empty());
        assert!(!empty_brief.is_clean_recorded_pass());
        assert_eq!(
            empty_brief.next_step.kind,
            BriefNextStepKind::LoadExactOwnerEvidence
        );
    }

    #[test]
    fn reviewed_artifact_match_distinguishes_exact_timing_only_and_unknown() {
        let owner = default_scope();

        // Exact recorded commit link.
        let exact_rows = vec![
            artifact_obs(
                "exact-commit",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(3)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("exact-pass"),
            ),
            check("exact-pass", 200, "test", "passed"),
            lifecycle("exact-complete", 250, "completed"),
        ];
        let exact = reduce_completion_brief(
            &exact_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(exact.status, CompletionBriefStatus::RecordedRevisionPass);
        assert!(exact.is_clean_recorded_pass());
        assert_eq!(
            exact.verification.revision_verdict,
            Some(RevisionVerdict::PassedForRecordedRevision)
        );
        let exact_check = exact
            .checks
            .iter()
            .find(|check| check.category == "test")
            .unwrap();
        assert!(exact_check.artifact_match.is_exact());
        assert_eq!(
            exact_check.artifact_match.label(),
            "exact_recorded_artifact_match"
        );
        assert!(
            exact_check
                .explanation
                .contains("matches the reviewed git_commit")
        );
        assert!(exact.reviewed_artifact.exact.is_some());
        assert!(
            exact
                .reviewed_artifact
                .explanation
                .contains("exact recorded artifact")
        );
        assert!(exact.mismatch_summary.is_none());
        assert!(exact.unresolved_contradiction.is_none());
        assert!(!exact.current_worktree_verified());
        assert!(exact.limitations.contains(&BRIEF_LIMITATION));

        // Timing-only: artifact observation exists in the exact scope but no
        // recorded link names the passing check.
        let timing_rows = vec![
            artifact_obs(
                "timing-diff",
                50,
                "diff",
                ArtifactRevisionValue::Known(known_token(4)),
                ObservationArtifactRevisionOrigin::AuthorizedWorkspaceCapture,
                None,
            ),
            check("timing-pass", 200, "test", "passed"),
            lifecycle("timing-complete", 250, "completed"),
        ];
        let timing = reduce_completion_brief(
            &timing_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(timing.status, CompletionBriefStatus::Unverified);
        assert!(!timing.is_clean_recorded_pass());
        assert_eq!(
            timing.verification.revision_verdict,
            Some(RevisionVerdict::RevisionOrCoverageUnknown)
        );
        let timing_check = timing
            .checks
            .iter()
            .find(|check| check.category == "test")
            .unwrap();
        assert_eq!(timing_check.artifact_match.label(), "timing_only");
        assert!(matches!(
            timing_check.artifact_match,
            ReviewedArtifactMatch::TimingOnly { .. }
        ));
        assert!(timing_check.explanation.contains("only timing"));
        assert_eq!(
            timing.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::TimingOnly)
        );
        let mismatch = timing.mismatch_summary.as_deref().expect("timing mismatch");
        assert!(
            mismatch.contains("only timing")
                || mismatch.contains("timing-only")
                || mismatch.contains("not an exact")
        );
        assert_eq!(
            timing.next_step.kind,
            BriefNextStepKind::LinkCheckToReviewedArtifact
        );
        assert!(
            timing
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::MissingExactLink)
        );
        assert_plain_language_has_no_reference_ids(
            mismatch,
            &["timing-diff", "timing-pass", "timing-complete"],
        );

        // Unknown artifact revision: no exact token, so timing is not usable
        // and the match stays unknown.
        let unknown_rows = vec![
            artifact_obs(
                "unknown-workspace",
                50,
                "workspace",
                ArtifactRevisionValue::Unknown,
                ObservationArtifactRevisionOrigin::Unknown,
                None,
            ),
            check("unknown-pass", 200, "test", "passed"),
            lifecycle("unknown-complete", 250, "completed"),
        ];
        let unknown = reduce_completion_brief(
            &unknown_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(unknown.status, CompletionBriefStatus::Unverified);
        assert!(!unknown.is_clean_recorded_pass());
        let unknown_check = unknown
            .checks
            .iter()
            .find(|check| check.category == "test")
            .unwrap();
        assert_eq!(unknown_check.artifact_match.label(), "unknown");
        assert!(matches!(
            unknown_check.artifact_match,
            ReviewedArtifactMatch::Unknown { .. }
        ));
        assert_eq!(
            unknown.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::ArtifactRevisionNotExact)
        );
        assert!(unknown.reviewed_artifact.exact.is_none());
        assert!(unknown.reviewed_artifact.selected.is_some());
        assert!(
            unknown
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::MissingExactLink)
        );
    }

    #[test]
    fn scope_receipt_variant_matches_kernel_and_enriches_chronology() {
        let owner = default_scope();
        let rows = vec![
            artifact_obs(
                "diff-artifact",
                50,
                "diff",
                ArtifactRevisionValue::Known(known_token(5)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("diff-pass"),
            ),
            check("diff-pass", 200, "test", "passed"),
            lifecycle("diff-complete", 250, "completed"),
        ];
        let receipt_scope = crate::review_receipt::revision::present_for_scope(
            &rows,
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            false,
        );
        let verdicts =
            reduce_decision_verdicts(&rows, &[], &[], Some(ReadSnapshot::from(SNAPSHOT)), false);
        let refs: Vec<&Observation> = rows.iter().collect();
        let incidents = reduce_decision_incidents(&refs, Some(ReadSnapshot::from(SNAPSHOT)), false);
        let revision =
            reduce_revision_verification(&rows, Some(ReadSnapshot::from(SNAPSHOT)), false);
        let brief = project_completion_brief_with_scope(
            &owner,
            &verdicts,
            &incidents,
            &revision,
            Some(&receipt_scope),
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::RecordedRevisionPass);
        assert!(brief.receipt.matched_scope);
        assert_eq!(
            brief.receipt.receipt_verdict,
            Some("passed_for_recorded_revision")
        );
        assert_eq!(
            brief.receipt.kernel_verdict,
            Some("passed_for_recorded_revision")
        );
        assert_eq!(brief.receipt.agrees_with_kernel, Some(true));
        assert!(brief.receipt.receipt_next_action.is_some());

        let full_receipt = receipt_for(&rows, &owner);
        let enriched = project_completion_brief(
            &owner,
            &verdicts,
            &incidents,
            &revision,
            Some(&full_receipt),
            false,
        );
        let pass_entry = enriched
            .chronology
            .iter()
            .find(|entry| entry.fact.event_id == "diff-pass")
            .unwrap();
        assert!(pass_entry.receipt_summary.is_some());
        assert!(enriched.receipt.matched_sequence_entries >= 1);
    }

    #[test]
    fn failed_lifecycle_without_cause_explains_missing_cause() {
        let owner = default_scope();
        let rows = vec![lifecycle("failed-run", 100, "failed")];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::Failed);
        assert!(!brief.is_clean_recorded_pass());
        assert_eq!(brief.lifecycle.value_state, BriefRecordedValueState::Known);
        assert_eq!(brief.lifecycle.state, Some(OutcomeState::Failed));
        assert!(brief.lifecycle.reason_code.is_none());
        assert!(brief.lifecycle.missing_cause_explanation.is_some());
        let cause = brief.missing_cause.as_ref().expect("missing cause");
        assert_eq!(
            cause.kind,
            BriefMissingCauseKind::LifecycleFailureCauseMissing
        );
        assert!(cause.explanation.contains("cause"));
        assert!(cause.explanation.contains("unknown"));
        assert!(
            brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::LifecycleFailure)
        );
        assert_eq!(
            brief.next_step.kind,
            BriefNextStepKind::InspectRecordedFailure
        );
        let mismatch = brief.mismatch_summary.as_deref().expect("mismatch");
        assert!(mismatch.contains("failed"));
        assert!(mismatch.contains("cause"));
        assert_plain_language_has_no_reference_ids(mismatch, &["failed-run"]);
    }

    #[test]
    fn different_reviewed_artifact_is_a_later_change_and_truncation_is_not_green() {
        let owner = default_scope();
        let rows = vec![
            artifact_obs(
                "revision-one",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(6)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("revision-pass"),
            ),
            check("revision-pass", 200, "test", "passed"),
            artifact_obs(
                "revision-two",
                300,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(7)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                None,
            ),
            lifecycle("revision-complete", 400, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert!(!brief.is_clean_recorded_pass());
        assert_eq!(brief.status, CompletionBriefStatus::LaterChangeWarning);
        let check = brief
            .checks
            .iter()
            .find(|check| check.category == "test")
            .unwrap();
        assert_eq!(check.artifact_match.label(), "different_revision");
        assert!(!check.artifact_match.is_exact());
        assert!(
            check
                .explanation
                .contains("does not match the reviewed artifact")
        );
        assert!(
            brief
                .conflicts
                .iter()
                .any(|conflict| conflict.kind == BriefConflictKind::ArtifactMismatch)
        );
        assert_eq!(
            brief.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::LinkedDifferentRevision)
        );
        let latest = brief.latest_change.as_ref().expect("latest change");
        assert_eq!(latest.kind, BriefChangeKind::ArtifactRevision);
        assert_eq!(latest.fact.event_id, "revision-two");
        assert!(brief.headline.starts_with("Latest change:"));
        assert!(brief.reviewed_artifact.exact.is_some());
        assert_eq!(
            brief.reviewed_artifact.exact.as_ref().unwrap().revision,
            Some(known_token(7))
        );

        // The same exact pass with a truncated page is partial and not green.
        let truncated = reduce_completion_brief(
            &rows[..2],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            true,
        );
        assert_eq!(truncated.status, CompletionBriefStatus::PartialCapture);
        assert!(!truncated.is_clean_recorded_pass());
        assert!(truncated.coverage.partial);
        assert!(truncated.coverage.page_truncated);
        assert_eq!(
            truncated.next_step.kind,
            BriefNextStepKind::ReloadPartialEvidence
        );
        assert_eq!(
            truncated.missing_cause.as_ref().map(|cause| cause.kind),
            Some(BriefMissingCauseKind::PartialCapture)
        );
    }

    fn overview_row<'a>(overview: &'a BriefOverview, label: &str) -> &'a str {
        overview
            .rows
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
            .unwrap_or_else(|| panic!("missing overview row {label}: {:?}", overview.rows))
    }

    fn waiting_row_value<'a>(overview: &'a BriefOverview, label: &str) -> &'a str {
        overview
            .rows
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
            .unwrap_or_else(|| panic!("missing overview row {label}: {:?}", overview.rows))
    }

    fn assert_no_checklist_rows(overview: &BriefOverview) {
        for removed in [
            "Outstanding risk",
            "Recorded checks",
            "Relevant checks",
            "Recovery",
            "Freshness",
            "Next inspection",
            "Intent",
            "Reported edits",
            "Coverage",
            "Latest step",
            "Next action",
        ] {
            assert!(
                overview.rows.iter().all(|row| row.label != removed),
                "{removed} must not return as a fixed checklist row: {:?}",
                overview.rows
            );
        }
        assert!(overview.rows.len() <= MAX_BRIEF_OVERVIEW_ROWS);
        for row in &overview.rows {
            assert!(
                !row.label.trim().is_empty(),
                "empty heading in {:?}",
                overview.rows
            );
            assert!(
                !row.value.trim().is_empty(),
                "empty value in {:?}",
                overview.rows
            );
            let value = row.value.to_ascii_lowercase();
            for boilerplate in [
                "no recorded check",
                "record an applicable check",
                "load the remaining evidence",
                "retained evidence",
                "earlier activity not loaded",
                "retained records",
                "details unknown",
                "unrecorded work is unknown",
                "write unverified",
                "freshness",
                "standalone recovery",
                "none recorded",
                "missing facts",
            ] {
                assert!(
                    !value.contains(boilerplate),
                    "{boilerplate} boilerplate leaked in {row:?}"
                );
            }
        }
        match (&overview.action, overview.rows.last()) {
            (Some(action), Some(last)) => {
                assert_eq!(last.label, "Action");
                assert_eq!(last.value, "Enter · Open exact evidence");
                assert_eq!(action.key, "Enter");
                assert_eq!(action.row_value(), last.value);
                assert!(overview.action_block.is_none());
            }
            (None, Some(last)) => {
                assert_ne!(last.label, "Action");
                assert!(overview.rows.iter().all(|row| row.label != "Action"));
            }
            (None, None) => {}
            other => panic!("inconsistent action rows: {other:?} {:?}", overview.rows),
        }
    }

    #[test]
    fn overview_completed_without_checks_shows_recorded_outcome_without_missing_check_advice() {
        let owner = default_scope();
        let rows = vec![lifecycle("complete-only", 100, "completed")];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert!(!brief.is_clean_recorded_pass());
        assert!(!brief.current_worktree_verified());
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::Outcome);
        assert_eq!(overview_row(&overview, "Reported outcome"), "Completed");
        assert!(row_missing(&overview, "Next action"));
        assert_no_checklist_rows(&overview);
        let action = overview.action.as_ref().expect("outcome action");
        assert_eq!(action.key, "Enter");
        assert_eq!(action.label, "Open exact evidence");
        assert_eq!(action.locality, BriefActionLocality::LocalMetadata);
        assert_eq!(action.target.kind, BriefTargetKind::Outcome);
        assert_eq!(action.target.event_id, "complete-only");
        assert_eq!(action.target.revision, 0);
        assert_eq!(action.target.occurrence, Some(1));
        assert_eq!(
            action.target.snapshot_id,
            Some(ReadSnapshot::from(SNAPSHOT))
        );
        assert_eq!(
            overview_row(&overview, "Action"),
            "Enter · Open exact evidence"
        );
    }

    fn row_missing(overview: &BriefOverview, label: &str) -> bool {
        overview.rows.iter().all(|row| row.label != label)
    }

    #[test]
    fn overview_failed_interrupted_and_missing_evidence_are_distinct() {
        let owner = default_scope();
        let failed = reduce_completion_brief(
            &[lifecycle("failed-run", 100, "failed")],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let interrupted = reduce_completion_brief(
            &[lifecycle("interrupted-run", 100, "interrupted")],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let no_evidence = reduce_completion_brief(
            &[],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let partial = reduce_completion_brief(
            &[check("partial-pass", 100, "test", "passed")],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            true,
        );
        let failed_overview = failed.overview();
        let interrupted_overview = interrupted.overview();
        let missing_overview = no_evidence.overview();
        let partial_overview = partial.overview();
        assert_eq!(failed_overview.lead.kind, BriefOverviewLeadKind::Outcome);
        assert_eq!(
            overview_row(&failed_overview, "Outcome"),
            "Failed · recorded agent outcome failed."
        );
        assert_eq!(
            overview_row(&interrupted_overview, "Outcome"),
            "Interrupted · recorded agent outcome interrupted."
        );
        assert_eq!(
            overview_row(&missing_overview, "Activity"),
            "No recorded activity for this session"
        );
        assert!(row_missing(&missing_overview, "Outcome"));
        assert!(row_missing(&partial_overview, "Outcome"));
        assert_eq!(
            overview_row(&partial_overview, "Checks"),
            "test check passed"
        );
        assert!(row_missing(&failed_overview, "Next action"));
        assert!(row_missing(&interrupted_overview, "Next action"));
        assert!(row_missing(&missing_overview, "Next action"));
        assert!(row_missing(&partial_overview, "Next action"));
        assert_ne!(
            overview_row(&failed_overview, "Outcome"),
            overview_row(&interrupted_overview, "Outcome")
        );
        for overview in [
            &failed_overview,
            &interrupted_overview,
            &missing_overview,
            &partial_overview,
        ] {
            assert_no_checklist_rows(overview);
            assert!(
                overview.rows.iter().all(|row| {
                    !row.value.contains("Freshness")
                        && !row.value.contains("No later recorded change")
                        && !row.value.contains("None recorded")
                }),
                "{:?}",
                overview.rows
            );
        }
    }

    #[test]
    fn overview_stale_check_lead_replaces_recovery_and_freshness_boilerplate() {
        let owner = default_scope();
        let rows = vec![
            check("pass-check", 200, "test", "passed"),
            edit("late-edit", 300),
            lifecycle("complete", 400, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::LaterChangeWarning);
        assert!(brief.incidents.is_empty());
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::StaleChecks);
        assert_eq!(overview.rows[0].label, "Stale checks");
        assert_eq!(
            overview.rows[0].value,
            "Check 'test' passed before a later recorded change; the pass does not cover it."
        );
        assert!(row_missing(&overview, "Next action"));
        assert_eq!(
            overview_row(&overview, "Changes"),
            "edited file · 1 added (reported)"
        );
        assert_eq!(overview_row(&overview, "Reported outcome"), "Completed");
        assert_no_checklist_rows(&overview);
        let plain = overview
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!plain.contains("recovered"), "{plain}");
        assert!(!plain.contains("verified"), "{plain}");
        assert!(plain.contains("does not cover"), "{plain}");
        assert!(!plain.contains("checks passed"), "{plain}");
        let target = overview.lead.target.as_ref().expect("stale target");
        assert_eq!(target.kind, BriefTargetKind::Change);
        assert_eq!(target.event_id, "late-edit");
        assert_eq!(target.source_id, SOURCE);
        assert_eq!(target.session_id, SESSION);
        assert_eq!(target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(target.turn_id.as_deref(), Some(TURN));
        assert_eq!(target.snapshot_id, Some(ReadSnapshot::from(SNAPSHOT)));
        assert_eq!(target.operation_id.as_deref(), Some("op-late-edit"));
        let action = overview.action.as_ref().expect("stale action");
        assert_eq!(action.target, *target);
        assert_eq!(action.locality, BriefActionLocality::PrivateLocal);
        assert_eq!(
            overview_row(&overview, "Action"),
            "Enter · Open exact evidence"
        );
        let references = overview
            .references
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(references.contains("pass-check"), "{references}");
        assert!(references.contains("late-edit"), "{references}");
    }

    #[test]
    fn overview_exact_recorded_pass_shows_observed_check_without_claiming_current_worktree() {
        let owner = default_scope();
        let rows = vec![
            artifact_obs(
                "exact-commit",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(3)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("exact-pass"),
            ),
            check("exact-pass", 200, "test", "passed"),
            lifecycle("exact-complete", 250, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.status, CompletionBriefStatus::RecordedRevisionPass);
        assert!(!brief.current_worktree_verified());
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::Outcome);
        assert_eq!(overview_row(&overview, "Checks"), "test check passed");
        assert_eq!(overview_row(&overview, "Reported outcome"), "Completed");
        assert!(row_missing(&overview, "Next action"));
        let plain = overview
            .rows
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!plain.contains("verified"), "{plain}");
        assert!(!plain.contains("current worktree"), "{plain}");
        assert_no_checklist_rows(&overview);
        let references = overview
            .references
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(references.contains("exact-commit"), "{references}");
        assert!(references.contains("exact-pass"), "{references}");
    }

    #[test]
    fn overview_plain_rows_contain_no_raw_ids_or_private_content() {
        let owner = default_scope();
        let mut failed_lifecycle = lifecycle("private-failure-event", 500, "failed");
        if let ObservationKind::Lifecycle { reason_code, .. } = &mut failed_lifecycle.kind {
            *reason_code = Some("internal_reason_code".into());
        }
        let rows = vec![
            artifact_obs(
                "secret-artifact-event",
                50,
                "git_commit",
                ArtifactRevisionValue::Known(known_token(1)),
                ObservationArtifactRevisionOrigin::ProducerDeclared,
                Some("pass-check"),
            ),
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            edit("late-edit", 300),
            failed_lifecycle,
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let overview = brief.overview();
        assert!(overview.rows.len() <= MAX_BRIEF_OVERVIEW_ROWS);
        assert!(overview.references.len() <= MAX_BRIEF_OVERVIEW_REFERENCES);
        let plain = overview
            .rows
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        for raw in [
            SOURCE,
            SESSION,
            WORKER,
            TURN,
            "fail-check",
            "pass-check",
            "late-edit",
            "private-failure-event",
            "secret-artifact-event",
            "internal_reason_code",
            "op-",
            "harness.",
        ] {
            assert!(
                !plain.contains(raw),
                "plain overview row leaked raw identity {raw}:\n{plain}"
            );
        }
        assert_plain_language_has_no_reference_ids(
            &plain,
            &[
                "fail-check",
                "pass-check",
                "late-edit",
                "private-failure-event",
            ],
        );
        // Exact identity remains available separately for a references view.
        let references = overview
            .references
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(references.contains(SOURCE), "{references}");
        assert!(references.contains(SESSION), "{references}");
        assert!(references.contains("fail-check"), "{references}");
        assert!(references.contains("private-failure-event"), "{references}");
        assert!(references.contains("snapshot 9"), "{references}");
        assert!(!references.contains("pass-check"), "{references}");
        assert!(
            !references.contains("secret-artifact-event"),
            "{references}"
        );
    }

    fn test_fact(event_id: &str, at: u64) -> FactRef {
        FactRef {
            source_id: ExtensionId::parse(SOURCE).unwrap(),
            session_id: Some(SESSION.into()),
            worker_id: Some(WORKER.into()),
            turn_id: Some(TURN.into()),
            operation_id: None,
            event_id: event_id.into(),
            revision: 0,
            observed_at_unix_ns: Some(at),
            snapshot_id: Some(ReadSnapshot::from(SNAPSHOT)),
        }
    }

    #[test]
    fn overview_completed_run_with_earlier_failure_stays_completed_and_uses_exact_fallback() {
        let owner = default_scope();
        let mut failed_tool = base(
            "failed-operation",
            100,
            ObservationKind::Tool {
                category: "other".into(),
                result: "failed".into(),
                operation: None,
            },
        );
        failed_tool.identity.operation_id = Some("op-failed-operation".into());
        let rows = vec![failed_tool, lifecycle("completed-run", 200, "completed")];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            true,
        );
        assert_eq!(brief.lifecycle.state, Some(OutcomeState::Completed));
        assert_ne!(brief.status, CompletionBriefStatus::Failed);
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(overview.rows[0].label, "Failed operation");
        assert_eq!(
            overview.rows[0].value,
            "An earlier operation failed. Recovery unknown."
        );
        assert!(row_missing(&overview, "Next action"));
        assert_eq!(overview_row(&overview, "Reported outcome"), "Completed");
        assert_no_checklist_rows(&overview);
        let plain = overview
            .rows
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [
            "Failed ·",
            "run failed",
            "completion is not supported",
            "recovered",
            "Freshness",
            "linked later passing attempt",
            "None recorded",
            "partial",
        ] {
            assert!(!plain.contains(forbidden), "{forbidden} leaked:\n{plain}");
        }
        let target = overview.lead.target.as_ref().expect("failure target");
        assert_eq!(target.kind, BriefTargetKind::Incident);
        assert_eq!(target.source_id, SOURCE);
        assert_eq!(target.session_id, SESSION);
        assert_eq!(target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(target.turn_id.as_deref(), Some(TURN));
        assert_eq!(target.operation_id.as_deref(), Some("op-failed-operation"));
        assert_eq!(target.event_id, "failed-operation");
        assert_eq!(target.revision, 0);
        assert_eq!(target.snapshot_id, Some(ReadSnapshot::from(SNAPSHOT)));
        assert_eq!(target.occurrence, Some(1));
        assert_eq!(target.operation_label, None);
        assert_eq!(target.cause_label.as_deref(), Some("Tool failed"));
        assert_eq!(overview.lead.operation, None);
        let references = overview
            .references
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(references.contains("failed-operation"), "{references}");
        assert!(references.contains("completed-run"), "{references}");
        assert!(references.contains("op-failed-operation"), "{references}");
        assert!(references.contains("Snapshot"), "{references}");
    }

    #[test]
    fn overview_known_failed_operation_states_operation_once_and_keeps_exact_target() {
        let owner = default_scope();
        let rows = vec![
            check("fail-check", 100, "test", "failed"),
            lifecycle("complete-after-fail", 200, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.lifecycle.state, Some(OutcomeState::Completed));
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(
            overview.rows[0].value,
            "Check test failed. Recovery unknown."
        );
        assert_eq!(overview.lead.operation.as_deref(), Some("Check · test"));
        let plain = overview
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            plain.matches("Check test").count(),
            1,
            "operation must be stated once: {plain}"
        );
        assert_eq!(plain.matches("test").count(), 1, "{plain}");
        let target = overview.lead.target.as_ref().expect("failure target");
        assert_eq!(target.kind, BriefTargetKind::Incident);
        assert_eq!(target.event_id, "fail-check");
        assert_eq!(target.revision, 0);
        assert_eq!(target.operation_id.as_deref(), Some("op-fail-check"));
        assert_eq!(target.snapshot_id, Some(ReadSnapshot::from(SNAPSHOT)));
        assert_eq!(target.occurrence, Some(1));
        assert_eq!(target.operation_label.as_deref(), Some("Check · test"));
        assert_eq!(target.cause_label.as_deref(), Some("Check test failed"));
        let action = overview.action.as_ref().expect("failed action");
        assert_eq!(action.lead, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(action.target, *target);
        assert_eq!(action.locality, BriefActionLocality::LocalMetadata);
        assert_no_checklist_rows(&overview);

        // Sibling scopes never enter plain rows or technical references.
        let sibling_rows = vec![
            check("fail-check", 100, "test", "failed"),
            with_scope(
                check("sibling-failure", 110, "lint", "failed"),
                SOURCE,
                SESSION,
                Some(OTHER_WORKER),
                Some(TURN),
            ),
            lifecycle("complete-after-fail", 200, "completed"),
        ];
        let sibling_brief = reduce_completion_brief(
            &sibling_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let sibling_overview = sibling_brief.overview();
        let sibling_references = sibling_overview
            .references
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !sibling_references.contains("sibling-failure"),
            "{sibling_references}"
        );
        assert!(
            !sibling_references.contains(OTHER_WORKER),
            "{sibling_references}"
        );
    }

    #[test]
    fn overview_waiting_and_current_work_lead_before_higher_cost_checklist() {
        let owner = default_scope();
        let rows = vec![
            check("fail-check", 100, "test", "failed"),
            lifecycle("complete", 200, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let mut summary = new_summary(&owner);
        summary.pending_request = SummaryValue::Known(PendingRequestSummary {
            kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            reason: PendingRequestReason::Approval,
            seen: Some(false),
            fact: test_fact("pending-request", 150),
        });
        let waiting = brief.overview_for(Some(&summary));
        assert_eq!(waiting.lead.kind, BriefOverviewLeadKind::Waiting);
        assert_eq!(waiting.rows[0].label, "Waiting");
        assert_eq!(
            waiting.rows[0].value,
            "Approval requested · unseen · waiting for your decision"
        );
        assert!(row_missing(&waiting, "Next action"));
        assert_eq!(waiting_row_value(&waiting, "Checks"), "test check failed");
        let request_target = waiting.lead.target.as_ref().expect("request target");
        assert_eq!(request_target.kind, BriefTargetKind::Request);
        assert_eq!(request_target.event_id, "pending-request");
        assert_eq!(request_target.source_id, SOURCE);
        assert_eq!(request_target.session_id, SESSION);
        assert_eq!(request_target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(request_target.turn_id.as_deref(), Some(TURN));
        assert_eq!(
            request_target.snapshot_id,
            Some(ReadSnapshot::from(SNAPSHOT))
        );
        let request_action = waiting.action.as_ref().expect("request action");
        assert_eq!(request_action.target, *request_target);
        assert_eq!(request_action.locality, BriefActionLocality::PrivateLocal);
        assert_eq!(
            request_action.local_reason,
            Some("private content stays local")
        );
        assert_eq!(
            waiting_row_value(&waiting, "Action"),
            "Enter · Open exact evidence"
        );
        assert_no_checklist_rows(&waiting);

        summary.pending_request = SummaryValue::Unknown;
        summary.latest_action = SummaryValue::Known(ActionSummary {
            kind: WorkActionKind::Command,
            result: ActionResult::Started,
            label: "Command".into(),
            fact: test_fact("active-command", 160),
        });
        summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
            state: OutcomeState::Running,
            reason_code: None,
            fact: test_fact("running-outcome", 170),
        });
        let current_brief = reduce_completion_brief(
            &[lifecycle("running-run", 200, "running")],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let current = current_brief.overview_for(Some(&summary));
        assert_eq!(current.lead.kind, BriefOverviewLeadKind::CurrentWork);
        assert_eq!(current.rows[0].label, "Current work");
        assert_eq!(current.rows[0].value, "Command started · run is active");
        assert!(row_missing(&current, "Next action"));
        let operation_target = current.lead.target.as_ref().expect("operation target");
        assert_eq!(operation_target.kind, BriefTargetKind::Operation);
        assert_eq!(operation_target.event_id, "active-command");
        assert_eq!(operation_target.source_id, SOURCE);
        assert_eq!(operation_target.session_id, SESSION);
        assert_eq!(operation_target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(operation_target.turn_id.as_deref(), Some(TURN));
        let operation_action = current.action.as_ref().expect("current action");
        assert_eq!(operation_action.target, *operation_target);
        assert_eq!(
            operation_action.locality,
            BriefActionLocality::LocalMetadata
        );
        assert_eq!(
            waiting_row_value(&current, "Action"),
            "Enter · Open exact evidence"
        );
        assert_no_checklist_rows(&current);

        summary.latest_action = SummaryValue::Unknown;
        let running_only = current_brief.overview_for(Some(&summary));
        assert_eq!(running_only.lead.kind, BriefOverviewLeadKind::CurrentWork);
        assert_eq!(
            running_only.rows[0].value,
            "Running · no current operation recorded."
        );
        assert_no_checklist_rows(&running_only);
    }

    #[test]
    fn overview_recovered_failure_never_becomes_a_current_failed_operation() {
        let owner = default_scope();
        let rows = vec![
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            lifecycle("complete", 300, "completed"),
        ];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert!(
            brief
                .incidents
                .iter()
                .any(|incident| incident.state == IncidentState::Recovered)
        );
        let overview = brief.overview();
        assert_ne!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        let plain = overview
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!plain.contains("Recovery"), "{plain}");
        assert!(!plain.contains("recovered"), "{plain}");
        assert!(!plain.contains("Freshness"), "{plain}");
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::Outcome);
    }
    #[test]
    fn overview_conservative_recovery_guards_keep_or_remove_target_correctly() {
        let owner = default_scope();
        // A matched comparable retry with known order removes the failed target.
        let matched_rows = vec![
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            lifecycle("complete", 300, "completed"),
        ];
        let matched = reduce_completion_brief(
            &matched_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(matched.incidents[0].state, IncidentState::Recovered);
        assert!(matched.incidents[0].target.is_none());
        let matched_overview = matched.overview();
        assert_ne!(
            matched_overview.lead.kind,
            BriefOverviewLeadKind::FailedOperation
        );
        assert!(
            matched_overview
                .action
                .as_ref()
                .is_none_or(|action| action.target.kind != BriefTargetKind::Incident),
            "{:?}",
            matched_overview.action
        );

        // A later edit after the pass does not establish recovery.
        let later_edit_rows = vec![
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            edit("late-edit", 300),
            lifecycle("complete", 400, "completed"),
        ];
        let later_edit = reduce_completion_brief(
            &later_edit_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(later_edit.incidents[0].state, IncidentState::Unresolved);
        assert_eq!(
            later_edit.incidents[0].blocker,
            Some(RecoveryBlocker::LaterChange)
        );
        let later_overview = later_edit.overview();
        assert_eq!(
            later_overview.lead.kind,
            BriefOverviewLeadKind::FailedOperation
        );
        let later_action = later_overview.action.as_ref().expect("later edit action");
        assert_eq!(later_action.target.kind, BriefTargetKind::Incident);
        assert_eq!(later_action.target.event_id, "fail-check");

        // Incomplete retained history does not quietly recover.
        let incomplete = reduce_completion_brief(
            &matched_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            true,
        );
        assert_eq!(incomplete.incidents[0].state, IncidentState::Unresolved);
        assert_eq!(
            incomplete.incidents[0].blocker,
            Some(RecoveryBlocker::IncompleteHistory)
        );
        let incomplete_overview = incomplete.overview();
        assert_eq!(
            incomplete_overview.lead.kind,
            BriefOverviewLeadKind::FailedOperation
        );
        assert_eq!(
            incomplete_overview
                .action
                .as_ref()
                .expect("incomplete action")
                .target
                .kind,
            BriefTargetKind::Incident
        );

        // Missing/tied ordering between the pass and a compatible edit blocks recovery.
        let ordering_rows = vec![
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            edit("tied-edit", 200),
            lifecycle("complete", 300, "completed"),
        ];
        let ordering = reduce_completion_brief(
            &ordering_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(ordering.incidents[0].state, IncidentState::Unresolved);
        assert_eq!(
            ordering.incidents[0].blocker,
            Some(RecoveryBlocker::OrderingUnknown)
        );
        let ordering_overview = ordering.overview();
        assert_eq!(
            ordering_overview.lead.kind,
            BriefOverviewLeadKind::FailedOperation
        );
        assert_eq!(
            ordering_overview
                .action
                .as_ref()
                .expect("ordering action")
                .target
                .kind,
            BriefTargetKind::Incident
        );

        // An interrupted execution at or after the pass does not recover.
        let interrupted_rows = vec![
            check("fail-check", 100, "test", "failed"),
            check("pass-check", 200, "test", "passed"),
            lifecycle("interrupted-after-pass", 300, "interrupted"),
        ];
        let interrupted = reduce_completion_brief(
            &interrupted_rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(interrupted.incidents[0].state, IncidentState::Unresolved);
        assert_eq!(
            interrupted.incidents[0].blocker,
            Some(RecoveryBlocker::InterruptedExecution)
        );
        let interrupted_overview = interrupted.overview();
        assert_eq!(
            interrupted_overview.lead.kind,
            BriefOverviewLeadKind::FailedOperation
        );
        assert_eq!(
            interrupted_overview
                .action
                .as_ref()
                .expect("interrupted action")
                .target
                .kind,
            BriefTargetKind::Incident
        );
    }

    #[test]
    fn overview_stale_snapshot_unknown_and_missing_targets_have_no_action_row() {
        let owner = default_scope();
        let rows = vec![lifecycle("complete-only", 100, "completed")];
        let mut brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert!(brief.overview().action.is_some());
        brief.snapshot_id = Some(ReadSnapshot::from(SNAPSHOT + 1));
        let stale = brief.overview();
        assert!(stale.action.is_none());
        assert_eq!(stale.action_block, Some(BriefActionBlock::StaleSnapshot));
        assert!(!stale.rows.is_empty());
        assert!(stale.rows.iter().all(|row| row.label != "Action"));
        assert!(stale.references.iter().any(|row| row.label == "Event"));

        brief.snapshot_id = Some(ReadSnapshot::from(SNAPSHOT));
        if let Some(fact) = brief.lifecycle.fact.as_mut() {
            fact.snapshot_id = None;
        }
        let unknown = brief.overview();
        assert!(unknown.action.is_none());
        assert_eq!(unknown.action_block, Some(BriefActionBlock::UnknownTarget));
        assert!(!unknown.rows.is_empty());
        assert!(unknown.rows.iter().all(|row| row.label != "Action"));

        let missing = reduce_completion_brief(
            &[],
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        )
        .overview();
        assert!(missing.action.is_none());
        assert_eq!(missing.action_block, Some(BriefActionBlock::MissingTarget));
        assert_eq!(
            overview_row(&missing, "Activity"),
            "No recorded activity for this session"
        );
        assert!(missing.rows.iter().all(|row| row.label != "Action"));
    }

    #[test]
    fn overview_denied_result_stays_local_and_never_leaks_private_text() {
        let owner = default_scope();
        let mut denied = base(
            "denied-shell",
            100,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "denied".into(),
                operation: Some("private-command-name".into()),
            },
        );
        denied.identity.operation_id = Some("op-denied".into());
        let rows = vec![denied, lifecycle("complete", 200, "completed")];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(
            overview.rows[0].value,
            "Shell command denied. Recovery unknown."
        );
        let action = overview.action.as_ref().expect("local denied action");
        assert_eq!(action.locality, BriefActionLocality::DeniedLocal);
        assert_eq!(action.local_reason, Some("denied result stays local"));
        assert_eq!(action.target.event_id, "denied-shell");
        assert_eq!(action.target.operation_id.as_deref(), Some("op-denied"));
        assert_eq!(
            action.target.cause_label.as_deref(),
            Some("Shell command denied")
        );
        for row in &overview.rows {
            assert!(!row.value.contains("private-command-name"), "{row:?}");
        }
        for row in &overview.references {
            assert!(!row.value.contains("private-command-name"), "{row:?}");
        }
    }

    #[test]
    fn overview_occurrence_is_unambiguous_for_repeated_operations_without_operation_id() {
        let owner = default_scope();
        let mut early = check("fail-early", 100, "test", "failed");
        early.identity.operation_id = None;
        let mut late = check("fail-late", 200, "test", "failed");
        late.identity.operation_id = None;
        let rows = vec![early, late, lifecycle("complete", 300, "completed")];
        let brief = reduce_completion_brief(
            &rows,
            &[],
            &[],
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        let overview = brief.overview();
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        let target = overview.lead.target.as_ref().expect("repeated target");
        assert_eq!(target.event_id, "fail-late");
        assert_eq!(target.operation_label.as_deref(), Some("Check · test"));
        assert_eq!(target.occurrence, Some(2));
        assert_eq!(
            overview
                .action
                .as_ref()
                .expect("repeated action")
                .target
                .occurrence,
            Some(2)
        );
        assert!(
            overview
                .references
                .iter()
                .any(|row| row.label == "Occurrence" && row.value == "2"),
            "{:?}",
            overview.references
        );
        let plain = overview
            .rows
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!plain.contains("fail-early"), "{plain}");
        assert!(!plain.contains("fail-late"), "{plain}");
    }
    #[test]
    fn overview_pi_failure_shape_enriches_exact_turn_and_failed_result_target() {
        let owner = scope(SOURCE, SESSION, Some(WORKER), Some("ux32-failure-request"));
        let mut call = base(
            "pi:test:ux32-failure-call:tool-0",
            20,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "started".into(),
                operation: None,
            },
        );
        call.identity.operation_id = Some("ux32-failure-operation".into());
        call.identity.turn_id = Some("ux32-failure-request".into());
        let mut result = base(
            "pi:test:ux32-failure-result:tool-result",
            25,
            ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
                operation: None,
            },
        );
        result.identity.operation_id = Some("ux32-failure-operation".into());
        // Pi tool results clear the provider turn; the exact operation call
        // carries the requesting turn.
        result.identity.turn_id = None;
        let mut completed = lifecycle("pi:test:ux32-failure-complete:lifecycle", 30, "completed");
        completed.identity.turn_id = Some("ux32-failure-request".into());
        let rows = [call, result, completed];
        let refs: Vec<&Observation> = rows.iter().collect();
        let summary = new_summary(&owner);
        let brief = project_session_overview_brief(
            &refs,
            &summary,
            &owner,
            Some(ReadSnapshot::from(SNAPSHOT)),
            None,
            false,
        );
        assert_eq!(brief.lifecycle.state, Some(OutcomeState::Completed));
        let overview = brief.overview_for(Some(&summary));
        assert_eq!(overview.lead.kind, BriefOverviewLeadKind::FailedOperation);
        assert_eq!(overview.rows[0].label, "Failed operation");
        assert_eq!(
            overview.rows[0].value,
            "Shell command failed. Recovery unknown."
        );
        assert!(row_missing(&overview, "Next action"));
        assert_eq!(
            overview_row(&overview, "Action"),
            "Enter · Open exact evidence"
        );
        assert_no_checklist_rows(&overview);
        let action = overview.action.as_ref().expect("failed operation action");
        let target = &action.target;
        assert_eq!(target.kind, BriefTargetKind::Incident);
        assert_eq!(target.source_id, SOURCE);
        assert_eq!(target.session_id, SESSION);
        assert_eq!(target.worker_id.as_deref(), Some(WORKER));
        assert_eq!(target.turn_id.as_deref(), Some("ux32-failure-request"));
        assert_eq!(
            target.operation_id.as_deref(),
            Some("ux32-failure-operation")
        );
        assert_eq!(target.event_id, "pi:test:ux32-failure-result:tool-result");
        assert_eq!(target.revision, 0);
        assert_eq!(target.snapshot_id, Some(ReadSnapshot::from(SNAPSHOT)));
        assert_eq!(target.occurrence, Some(1));
        assert_eq!(target.operation_label.as_deref(), Some("Shell command"));
        assert_eq!(target.cause_label.as_deref(), Some("Shell command failed"));
        let plain = overview
            .rows
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        for raw in [
            "ux32-failure-operation",
            "ux32-failure-request",
            "ux32-failure-result",
            "pi:test",
        ] {
            assert!(!plain.contains(raw), "{raw} leaked in plain rows: {plain}");
        }
        let references = overview
            .references
            .iter()
            .map(|row| format!("{} {}", row.label, row.value))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            references.contains("ux32-failure-operation"),
            "{references}"
        );
        assert!(references.contains("ux32-failure-request"), "{references}");
        assert!(references.contains("pi:test:ux32-failure-result:tool-result"));
        assert!(references.contains("Occurrence 1"), "{references}");
    }
}
