//! Decision-first review screen opened from Home with one Enter.
//!
//! This module is a typed presenter and state machine over already-safe page
//! and review inputs. Integration constructs [`DecisionReviewInput`] from the
//! C1 completion brief, incident/revision facts and the selected [`InboxItem`].
//! The presenter leads with the decision answer, exact safe subject, recorded
//! human time, recovery status, reported target (only when disclosure allows
//! it), missing cause, recommended check, test timing beside artifact linkage
//! and incident details. Existing Review and Activity routes stay one typed
//! action away, and technical provenance stays one `#` action deeper.
//!
//! Safety rules enforced by construction:
//! - ordinary rendering never includes raw source/session/worker/turn/event
//!   identifiers, paths, commands or payload text; caller strings are
//!   whitespace-normalized, clipped and redacted before presentation;
//! - a reported target is rendered only for `TargetAccess::Allowed`; denied,
//!   uncaptured, sensitive or unavailable access renders an explicit withheld
//!   reason and drops the target text before it reaches the state;
//! - exact retained failure routing is built only from an incident whose
//!   original failure fact matches the selected exact owner scope; it never
//!   substitutes the first discovery event;
//! - the screen never certifies the present worktree, a checkout or a release;
//!   a recorded pass describes retained evidence only;
//! - there is no provider-name branch and no invented fact, time or cause.
//!
//! Integration: on one Enter from Home either forward the key through the B3
//! [`DecisionNavigation`] (which opens the inspector/return frame) and then call
//! [`DecisionReviewState::open_from_navigation`], or call `open_from_navigation`
//! directly from the queue. On [`DecisionReviewEvent::ReturnToOrigin`] call
//! [`DecisionReviewState::restore_origin`] so B3 restores exact owner, filter,
//! scroll and frozen order. Forward plain keys through
//! [`DecisionReviewState::handle_key`] and call [`draw`] after
//! [`DecisionReviewState::set_viewport`].

#![allow(dead_code)] // Consumed by the integration owner after shared-root wiring.

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::decision_incidents::{
    IncidentResult, IncidentState, MAX_INCIDENT_EVIDENCE_REFS,
};
use agenturm_kernel::decision_verdict::DecisionArtifactBinding;
use agenturm_kernel::evidence_contracts::{
    EvidenceReference, EvidenceReferenceKind, EvidenceReferenceRole,
};
use agenturm_kernel::exception_candidates::ExceptionScope;
use agenturm_kernel::work_summary::{CheckResult, FactRef};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::model::{InboxItem, human_time};
use super::state::InboxActionRequest;
use super::{
    DecisionNavigation, DecisionOwnerKey, DecisionPlace, InboxAction, InboxActionKind,
    InboxActionTarget,
};
use crate::components;
use crate::{heading_style, label_style, surface, theme};

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
const SUBJECT_FALLBACK: &str = "Recorded run";
const OWNER_FALLBACK: &str = "Unknown runtime";
const HEADLINE_FALLBACK: &str = "No recorded summary.";
const CHECK_FALLBACK: &str = "check";
const MAX_SUBJECT_CELLS: usize = 96;
const MAX_TEXT_CELLS: usize = 240;
const MAX_LABEL_CELLS: usize = 96;
pub const WORKTREE_LIMITATION: &str = "Retained evidence only · checkout not verified";

/// Plain-language decision answer status from the C1 completion brief.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecisionAnswerStatus {
    NoEvidence,
    Failed,
    LaterChangeWarning,
    UnknownOrdering,
    ChecksUnsupported,
    PartialCapture,
    NoApplicableCheck,
    ConflictingClaims,
    RecordedRevisionPass,
    #[default]
    Unverified,
}

impl DecisionAnswerStatus {
    /// Operator-facing status. Never says "verified" or certifies a worktree.
    pub fn label(self) -> &'static str {
        match self {
            Self::NoEvidence => "No retained evidence",
            Self::Failed => "Failed",
            Self::LaterChangeWarning => "Later change warning",
            Self::UnknownOrdering => "Ordering unknown",
            Self::ChecksUnsupported => "Checks not captured",
            Self::PartialCapture => "Partial history",
            Self::NoApplicableCheck => "No applicable check",
            Self::ConflictingClaims => "Conflicting claims",
            Self::RecordedRevisionPass => "Recorded check passed",
            Self::Unverified => "Not established",
        }
    }

    /// Stable provider-neutral technical token for the deeper provenance view.
    pub fn code(self) -> &'static str {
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

/// Explicit disclosure state for a reported target. Only `Allowed` permits the
/// target label to be presented; every other state is fail-closed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TargetAccess {
    Allowed,
    PermissionDenied,
    OutputNotCaptured,
    SensitiveWithheld,
    #[default]
    Unavailable,
}

impl TargetAccess {
    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// Safe reason shown when the target is not disclosed.
    pub fn withheld_reason(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::PermissionDenied => "permission denied",
            Self::OutputNotCaptured => "output not captured",
            Self::SensitiveWithheld => "withheld at this boundary",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::PermissionDenied => "permission_denied",
            Self::OutputNotCaptured => "output_not_captured",
            Self::SensitiveWithheld => "sensitive_withheld",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Safe missing-cause input mapped from the brief cause. Text is sanitized.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MissingCauseInput {
    pub label: String,
    pub explanation: String,
}

impl MissingCauseInput {
    pub fn new(label: impl Into<String>, explanation: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            explanation: explanation.into(),
        }
    }
}

/// Safe recommended-check input mapped from the brief next step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecommendedCheckInput {
    pub category: Option<String>,
    pub text: String,
}

impl RecommendedCheckInput {
    pub fn new(category: Option<&str>, text: impl Into<String>) -> Self {
        Self {
            category: category.map(str::to_owned),
            text: text.into(),
        }
    }
}

/// One check with its timing and artifact association kept beside each other.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewCheckInput {
    pub category: String,
    pub result: CheckResult,
    pub observed_at_unix_ns: Option<u64>,
    pub binding: DecisionArtifactBinding,
    pub artifact_label: Option<String>,
    pub stale: bool,
    pub ordering_unknown: bool,
    pub latest: bool,
}

impl ReviewCheckInput {
    pub fn new(
        category: impl Into<String>,
        result: CheckResult,
        observed_at_unix_ns: Option<u64>,
        binding: DecisionArtifactBinding,
    ) -> Self {
        Self {
            category: category.into(),
            result,
            observed_at_unix_ns,
            binding,
            artifact_label: None,
            stale: false,
            ordering_unknown: false,
            latest: true,
        }
    }

    pub fn with_artifact_label(mut self, label: impl Into<String>) -> Self {
        self.artifact_label = Some(label.into());
        self
    }

    pub fn with_stale(mut self, stale: bool) -> Self {
        self.stale = stale;
        self
    }

    pub fn with_ordering_unknown(mut self, ordering_unknown: bool) -> Self {
        self.ordering_unknown = ordering_unknown;
        self
    }

    pub fn with_latest(mut self, latest: bool) -> Self {
        self.latest = latest;
        self
    }
}

/// One safely presented later attempt linked to a failed incident.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewAttemptInput {
    pub outcome: IncidentResult,
    pub observed_at_unix_ns: Option<u64>,
    pub plain_language: String,
}

impl ReviewAttemptInput {
    pub fn new(
        outcome: IncidentResult,
        observed_at_unix_ns: Option<u64>,
        plain_language: impl Into<String>,
    ) -> Self {
        Self {
            outcome,
            observed_at_unix_ns,
            plain_language: plain_language.into(),
        }
    }
}

/// One failed-attempt incident mapped from the kernel reduction / C1 brief.
/// `original_fact` and `evidence` are exact routing identities only and are
/// never rendered as raw identifiers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewIncidentInput {
    pub state: IncidentState,
    pub original_outcome: IncidentResult,
    pub original_fact: FactRef,
    pub observed_at_unix_ns: Option<u64>,
    pub original_plain_language: String,
    pub later_attempts: Vec<ReviewAttemptInput>,
    pub later_attempts_truncated: bool,
    pub evidence: Vec<EvidenceReference>,
    pub evidence_truncated: bool,
}

impl ReviewIncidentInput {
    pub fn new(
        state: IncidentState,
        original_outcome: IncidentResult,
        original_fact: FactRef,
    ) -> Self {
        Self {
            state,
            original_outcome,
            original_fact,
            observed_at_unix_ns: None,
            original_plain_language: String::new(),
            later_attempts: Vec::new(),
            later_attempts_truncated: false,
            evidence: Vec::new(),
            evidence_truncated: false,
        }
    }

    pub fn with_observed_at(mut self, observed_at_unix_ns: Option<u64>) -> Self {
        self.observed_at_unix_ns = observed_at_unix_ns;
        self
    }

    pub fn with_original_plain_language(mut self, text: impl Into<String>) -> Self {
        self.original_plain_language = text.into();
        self
    }

    pub fn with_later_attempts(mut self, attempts: Vec<ReviewAttemptInput>) -> Self {
        self.later_attempts = attempts;
        self
    }

    pub fn with_later_attempts_truncated(mut self, truncated: bool) -> Self {
        self.later_attempts_truncated = truncated;
        self
    }

    pub fn with_evidence(mut self, evidence: Vec<EvidenceReference>) -> Self {
        self.evidence = evidence;
        self
    }

    pub fn with_evidence_truncated(mut self, truncated: bool) -> Self {
        self.evidence_truncated = truncated;
        self
    }
}

/// Safe provenance row shown only in the deeper references view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvenanceEntryInput {
    pub label: String,
    pub value: String,
}

impl ProvenanceEntryInput {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// Safe page/review input for one decision. Integration builds this from the
/// C1 brief, incident/revision facts and the selected inbox item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionReviewInput {
    pub item: InboxItem,
    pub status: DecisionAnswerStatus,
    pub headline: String,
    pub recorded_at_unix_ns: Option<u64>,
    pub reported_target: Option<String>,
    pub target_access: TargetAccess,
    pub missing_cause: Option<MissingCauseInput>,
    pub recommended_check: Option<RecommendedCheckInput>,
    pub checks: Vec<ReviewCheckInput>,
    pub incidents: Vec<ReviewIncidentInput>,
    pub provenance: Vec<ProvenanceEntryInput>,
    pub limitations: Vec<String>,
    pub coverage_partial: bool,
    pub coverage_note: Option<String>,
    pub review_available: bool,
    pub work_log_available: bool,
}

impl DecisionReviewInput {
    /// Start from the selected inbox item. Route availability and the fallback
    /// headline/reason come from that exact item; everything else is supplied
    /// by the integration mapping from the C1 brief and kernel facts.
    pub fn from_item(item: InboxItem) -> Self {
        let session_scoped = item.scope.session_id.is_some();
        let headline = item.reason.clone();
        let recorded_at_unix_ns = item.observed_at_unix_ns;
        Self {
            item,
            status: DecisionAnswerStatus::Unverified,
            headline,
            recorded_at_unix_ns,
            reported_target: None,
            target_access: TargetAccess::Unavailable,
            missing_cause: None,
            recommended_check: None,
            checks: Vec::new(),
            incidents: Vec::new(),
            provenance: Vec::new(),
            limitations: Vec::new(),
            coverage_partial: false,
            coverage_note: None,
            review_available: session_scoped,
            work_log_available: session_scoped,
        }
    }

    pub fn with_status(mut self, status: DecisionAnswerStatus) -> Self {
        self.status = status;
        self
    }

    pub fn with_headline(mut self, headline: impl Into<String>) -> Self {
        self.headline = headline.into();
        self
    }

    pub fn with_recorded_at(mut self, unix_ns: Option<u64>) -> Self {
        self.recorded_at_unix_ns = unix_ns;
        self
    }

    pub fn with_reported_target(mut self, target: impl Into<String>, access: TargetAccess) -> Self {
        self.reported_target = Some(target.into());
        self.target_access = access;
        self
    }

    pub fn with_target_access(mut self, access: TargetAccess) -> Self {
        self.target_access = access;
        self
    }

    pub fn with_missing_cause(
        mut self,
        label: impl Into<String>,
        explanation: impl Into<String>,
    ) -> Self {
        self.missing_cause = Some(MissingCauseInput::new(label, explanation));
        self
    }

    pub fn with_recommended_check(
        mut self,
        category: Option<&str>,
        text: impl Into<String>,
    ) -> Self {
        self.recommended_check = Some(RecommendedCheckInput::new(category, text));
        self
    }

    pub fn with_checks(mut self, checks: Vec<ReviewCheckInput>) -> Self {
        self.checks = checks;
        self
    }

    pub fn with_incidents(mut self, incidents: Vec<ReviewIncidentInput>) -> Self {
        self.incidents = incidents;
        self
    }

    pub fn with_provenance(mut self, label: impl Into<String>, value: impl Into<String>) -> Self {
        self.provenance
            .push(ProvenanceEntryInput::new(label, value));
        self
    }

    pub fn with_limitation(mut self, limitation: impl Into<String>) -> Self {
        self.limitations.push(limitation.into());
        self
    }

    pub fn with_coverage(mut self, partial: bool, note: Option<&str>) -> Self {
        self.coverage_partial = partial;
        self.coverage_note = note.map(str::to_owned);
        self
    }

    pub fn with_review_available(mut self, available: bool) -> Self {
        self.review_available = available;
        self
    }

    pub fn with_work_log_available(mut self, available: bool) -> Self {
        self.work_log_available = available;
        self
    }
}

/// Safe subject line: exact selected task label and owner display line. Neither
/// field contains raw identity tokens after sanitization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionReviewSubject {
    pub task: String,
    pub owner: String,
}

/// Bounded recovery summary derived from the supplied incidents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoverySummary {
    NotRecorded,
    Recovered { passing_attempts: usize },
    Unresolved,
    Mixed { recovered: usize, unresolved: usize },
}

impl RecoverySummary {
    pub fn label(self) -> String {
        match self {
            Self::NotRecorded => "no recorded failed attempt".into(),
            Self::Recovered {
                passing_attempts: 1,
            } => "recovered by 1 linked later passing attempt".into(),
            Self::Recovered {
                passing_attempts: count,
            } if count > 1 => {
                format!("recovered by {count} linked later passing attempts")
            }
            Self::Recovered { .. } => "recovered by a proven linked later attempt".into(),
            Self::Unresolved => "unresolved · no linked later passing attempt".into(),
            Self::Mixed {
                recovered,
                unresolved,
            } => format!("mixed · {recovered} recovered, {unresolved} unresolved"),
        }
    }
}

/// Presented reported-target state. Allowed carries a sanitized label; withheld
/// carries only a closed reason and no target text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReportedTargetView {
    NotRecorded,
    Allowed(String),
    Withheld { reason: &'static str },
}

impl ReportedTargetView {
    pub fn label(&self) -> String {
        match self {
            Self::NotRecorded => "not recorded".into(),
            Self::Allowed(target) => target.clone(),
            Self::Withheld { reason } => format!("not shown · {reason}"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CauseView {
    pub label: String,
    pub explanation: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecommendedCheckView {
    pub category: Option<String>,
    pub text: String,
}

/// One check view. Timing and artifact linkage are presented together.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckView {
    pub category: String,
    pub result: CheckResult,
    pub observed_at_unix_ns: Option<u64>,
    pub human_time: String,
    pub binding: DecisionArtifactBinding,
    pub artifact_label: Option<String>,
    pub timing: String,
    pub linkage: String,
    pub latest: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttemptView {
    pub outcome: IncidentResult,
    pub human_time: String,
    pub plain_language: String,
}

/// One incident view with safe evidence lines; raw references stay out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IncidentView {
    pub state: IncidentState,
    pub original_outcome: IncidentResult,
    pub human_time: String,
    pub original_plain_language: String,
    pub recovery: String,
    pub later_attempts: Vec<AttemptView>,
    pub later_attempts_truncated: bool,
    pub evidence_lines: Vec<String>,
    pub evidence_truncated: bool,
    pub exact_failure_available: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvenanceEntryView {
    pub label: String,
    pub value: String,
}

/// Presented decision review. Every field is safe for ordinary rendering or the
/// explicit deeper technical provenance toggle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionReview {
    pub status: DecisionAnswerStatus,
    pub headline: String,
    pub subject: DecisionReviewSubject,
    pub human_time: String,
    pub recovery: RecoverySummary,
    pub reported_target: ReportedTargetView,
    pub missing_cause: Option<CauseView>,
    pub recommended_check: Option<RecommendedCheckView>,
    pub checks: Vec<CheckView>,
    pub incidents: Vec<IncidentView>,
    pub provenance: Vec<ProvenanceEntryView>,
    pub coverage_partial: bool,
    pub coverage_note: Option<String>,
    pub limitations: Vec<String>,
    pub has_retained_failure: bool,
    pub review_available: bool,
    pub work_log_available: bool,
}

impl DecisionReview {
    /// Explicitly always false: retained evidence never certifies the current
    /// worktree, checkout or release.
    pub fn current_worktree_verified(&self) -> bool {
        false
    }

    /// Alias making the non-certification boundary explicit at call sites.
    pub fn certifies_current_worktree(&self) -> bool {
        false
    }
}

/// Typed target for the existing Activity route, scoped to the exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionReviewWorkLogTarget {
    pub scope: ExceptionScope,
    pub evidence: Vec<EvidenceReference>,
    pub snapshot_id: Option<ReadSnapshot>,
}

/// One explicit destination requested from the review screen. None executes a
/// command, opens an investigation or mutates evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecisionReviewAction {
    InspectRetainedFailure {
        request: Box<InboxActionRequest>,
        incident_index: usize,
    },
    OpenReview {
        request: Box<InboxActionRequest>,
    },
    OpenWorkLog {
        target: Box<DecisionReviewWorkLogTarget>,
    },
    Existing {
        request: Box<InboxActionRequest>,
    },
}

impl DecisionReviewAction {
    pub fn label(&self) -> String {
        match self {
            Self::InspectRetainedFailure { .. } => "Inspect retained failure".into(),
            Self::OpenReview { .. } => "Review the work".into(),
            Self::OpenWorkLog { .. } => "Activity".into(),
            Self::Existing { request } => {
                let label = request.action.label.trim();
                if label.is_empty() {
                    "Open existing action".into()
                } else {
                    label.to_owned()
                }
            }
        }
    }
}

/// Result of routing one key press. No side effect happens inside the module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DecisionReviewEvent {
    None,
    ReturnToOrigin { origin: Box<DecisionPlace> },
    Activate(DecisionReviewAction),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RetainedFailureRoute {
    incident_index: usize,
    evidence: Vec<EvidenceReference>,
}

/// Decision-review state. Holds the safe presentation, the exact B3 origin to
/// restore and exact private routing identities that are never rendered.
#[derive(Clone)]
pub struct DecisionReviewState {
    review: DecisionReview,
    origin: DecisionPlace,
    selection_generation: u64,
    owner_key: DecisionOwnerKey,
    item_id: agenturm_kernel::exception_candidates::ExceptionCandidateId,
    item_scope: ExceptionScope,
    item_snapshot: Option<ReadSnapshot>,
    item_action: InboxAction,
    item_evidence: Vec<EvidenceReference>,
    retained_failure: Option<RetainedFailureRoute>,
    review_available: bool,
    work_log_available: bool,
    show_provenance: bool,
    scroll: usize,
    viewport_width: u16,
    viewport_height: u16,
}

impl std::fmt::Debug for DecisionReviewState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecisionReviewState")
            .field("review", &self.review)
            .field("show_provenance", &self.show_provenance)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

impl DecisionReviewState {
    /// Open from an already-captured B3 origin place.
    pub fn open(input: DecisionReviewInput, origin: DecisionPlace) -> Self {
        Self::build(input, origin, 0)
    }

    /// Open the decision review for the exact selected Home item. The input
    /// must belong to the exact live selection (same candidate id and scope) or
    /// nothing is opened. From the queue this uses the B3 inspector return frame
    /// (`open_inspector`); if the caller already forwarded Enter through
    /// [`DecisionNavigation::handle_key`], the existing origin place is reused.
    pub fn open_from_navigation(
        navigation: &mut DecisionNavigation,
        input: DecisionReviewInput,
    ) -> Option<Self> {
        let selected = navigation.selected_item()?;
        if selected.id != input.item.id || selected.scope != input.item.scope {
            return None;
        }
        let generation = navigation.selection_generation();
        let origin = if navigation.view() == super::InboxView::Queue {
            if !navigation.open_inspector() {
                return None;
            }
            navigation.origin_place()?.clone()
        } else {
            navigation.origin_place()?.clone()
        };
        Some(Self::build(input, origin, generation))
    }

    fn build(input: DecisionReviewInput, origin: DecisionPlace, selection_generation: u64) -> Self {
        let owner_key = DecisionOwnerKey::from_item(&input.item);
        let item_id = input.item.id.clone();
        let item_scope = input.item.scope.clone();
        let item_snapshot = input.item.snapshot_id;
        let item_action = input.item.action.clone();
        let item_evidence = input.item.evidence.clone();
        let prepared = prepare_review(&input);
        let review = prepared.review;
        let review_available = review.review_available;
        let work_log_available = review.work_log_available;
        Self {
            review,
            origin,
            selection_generation,
            owner_key,
            item_id,
            item_scope,
            item_snapshot,
            item_action,
            item_evidence,
            retained_failure: prepared.failure,
            review_available,
            work_log_available,
            show_provenance: false,
            scroll: 0,
            viewport_width: 0,
            viewport_height: 0,
        }
    }

    pub fn review(&self) -> &DecisionReview {
        &self.review
    }

    pub fn owner_key(&self) -> &DecisionOwnerKey {
        &self.owner_key
    }

    pub fn origin(&self) -> &DecisionPlace {
        &self.origin
    }

    pub fn origin_owner(&self) -> Option<&DecisionOwnerKey> {
        self.origin.selected_owner.as_ref()
    }

    pub fn show_provenance(&self) -> bool {
        self.show_provenance
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Existing render convention: the shell sets the viewport before drawing
    /// and before routing scroll keys.
    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.viewport_width = width;
        self.viewport_height = height;
        self.scroll = self.scroll.min(self.max_scroll());
    }

    /// Restore the captured B3 origin (exact owner, filter, scroll, references
    /// toggle and frozen order) through the navigation return stack.
    pub fn restore_origin(&self, navigation: &mut DecisionNavigation) -> bool {
        navigation.back_to_origin()
    }

    pub fn retained_failure_action(&self) -> Option<DecisionReviewAction> {
        let failure = self.retained_failure.as_ref()?;
        let label = if self.item_action.kind == InboxActionKind::InspectRecordedFailure {
            self.item_action.label.clone()
        } else {
            "Recorded failures".to_owned()
        };
        let target = InboxActionTarget::RecordedFailure {
            scope: self.item_scope.clone(),
            evidence: failure.evidence.clone(),
        };
        let request = self.request(InboxActionKind::InspectRecordedFailure, label, target);
        Some(DecisionReviewAction::InspectRetainedFailure {
            request: Box::new(request),
            incident_index: failure.incident_index,
        })
    }

    pub fn review_action(&self) -> Option<DecisionReviewAction> {
        if !self.review_available {
            return None;
        }
        let label = if self.item_action.kind == InboxActionKind::InspectReviewChronology {
            self.item_action.label.clone()
        } else {
            "Review the work".to_owned()
        };
        let target = InboxActionTarget::ReviewChronology {
            scope: self.item_scope.clone(),
            evidence: self.item_evidence.clone(),
        };
        let request = self.request(InboxActionKind::InspectReviewChronology, label, target);
        Some(DecisionReviewAction::OpenReview {
            request: Box::new(request),
        })
    }

    pub fn work_log_action(&self) -> Option<DecisionReviewAction> {
        if !self.work_log_available {
            return None;
        }
        Some(DecisionReviewAction::OpenWorkLog {
            target: Box::new(DecisionReviewWorkLogTarget {
                scope: self.item_scope.clone(),
                evidence: self.item_evidence.clone(),
                snapshot_id: self.item_snapshot,
            }),
        })
    }

    pub fn existing_action(&self) -> Option<DecisionReviewAction> {
        let request = self.request(
            self.item_action.kind,
            self.item_action.label.clone(),
            self.item_action.target.clone(),
        );
        Some(DecisionReviewAction::Existing {
            request: Box::new(request),
        })
    }

    /// Primary Enter destination: exact retained failure first when available,
    /// then the selected item's own request/diagnostics action, then existing
    /// Review chronology.
    pub fn primary_action(&self) -> Option<DecisionReviewAction> {
        if let Some(action) = self.retained_failure_action() {
            return Some(action);
        }
        match self.item_action.kind {
            InboxActionKind::InspectReviewChronology => {
                self.review_action().or_else(|| self.existing_action())
            }
            InboxActionKind::InspectRecordedFailure => {
                self.existing_action().or_else(|| self.review_action())
            }
            InboxActionKind::InspectRequest
            | InboxActionKind::OpenCollectionDiagnostics
            | InboxActionKind::VerifiedNativeReturn
            | InboxActionKind::CopySafeResumeFallback => self
                .existing_action()
                .or_else(|| self.review_action())
                .or_else(|| self.work_log_action()),
        }
    }

    fn request(
        &self,
        kind: InboxActionKind,
        label: String,
        target: InboxActionTarget,
    ) -> InboxActionRequest {
        InboxActionRequest {
            candidate_id: self.item_id.clone(),
            scope: self.item_scope.clone(),
            action: InboxAction {
                kind,
                label,
                target,
                copy_only: kind.is_copy_only(),
                recheck_before_handoff: kind.is_verified_native_return() || kind.is_copy_only(),
            },
            snapshot_id: self.item_snapshot,
            selection_generation: self.selection_generation,
        }
    }

    pub fn handle_key(&mut self, key: KeyCode) -> DecisionReviewEvent {
        match key {
            KeyCode::Esc if self.show_provenance => {
                self.show_provenance = false;
                self.scroll = 0;
                DecisionReviewEvent::None
            }
            KeyCode::Esc => DecisionReviewEvent::ReturnToOrigin {
                origin: Box::new(self.origin.clone()),
            },
            KeyCode::Enter => self
                .primary_action()
                .map(DecisionReviewEvent::Activate)
                .unwrap_or(DecisionReviewEvent::None),
            KeyCode::Char('n' | 'N') => self
                .retained_failure_action()
                .map(DecisionReviewEvent::Activate)
                .unwrap_or(DecisionReviewEvent::None),
            KeyCode::Char('v' | 'V') => self
                .review_action()
                .map(DecisionReviewEvent::Activate)
                .unwrap_or(DecisionReviewEvent::None),
            KeyCode::Char('2') => self
                .work_log_action()
                .map(DecisionReviewEvent::Activate)
                .unwrap_or(DecisionReviewEvent::None),
            KeyCode::Char('#') => {
                self.show_provenance = !self.show_provenance;
                if self.show_provenance {
                    self.scroll = self.provenance_scroll();
                }
                self.scroll = self.scroll.min(self.max_scroll());
                DecisionReviewEvent::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll = self.scroll.saturating_sub(1);
                DecisionReviewEvent::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll = self.scroll.saturating_add(1).min(self.max_scroll());
                DecisionReviewEvent::None
            }
            KeyCode::PageUp => {
                let step = self.page_step();
                self.scroll = self.scroll.saturating_sub(step);
                DecisionReviewEvent::None
            }
            KeyCode::PageDown => {
                let step = self.page_step();
                self.scroll = self.scroll.saturating_add(step).min(self.max_scroll());
                DecisionReviewEvent::None
            }
            KeyCode::Home => {
                self.scroll = 0;
                DecisionReviewEvent::None
            }
            KeyCode::End => {
                self.scroll = self.max_scroll();
                DecisionReviewEvent::None
            }
            _ => DecisionReviewEvent::None,
        }
    }

    /// Route a raw terminal key. Text-entry focus suspends every shortcut.
    pub fn handle_key_event(
        &mut self,
        key: KeyEvent,
        text_input_active: bool,
    ) -> DecisionReviewEvent {
        if text_input_active {
            return DecisionReviewEvent::None;
        }
        let Some(code) = crate::keymap::plain(key) else {
            return DecisionReviewEvent::None;
        };
        self.handle_key(code)
    }

    fn inner_width(&self) -> usize {
        let width = if self.viewport_width >= MIN_WIDTH {
            self.viewport_width
        } else {
            80
        };
        usize::from(width.saturating_sub(2)).max(1)
    }

    fn inner_height(&self) -> usize {
        let height = if self.viewport_height >= MIN_HEIGHT {
            self.viewport_height
        } else {
            24
        };
        usize::from(height.saturating_sub(4)).max(1)
    }

    fn page_step(&self) -> usize {
        self.inner_height().max(1)
    }

    fn max_scroll(&self) -> usize {
        let lines = self.content_lines(self.inner_width()).len();
        lines.saturating_sub(self.inner_height())
    }

    fn provenance_scroll(&self) -> usize {
        let lines = self.content_lines(self.inner_width());
        lines
            .iter()
            .position(|line| {
                line.spans
                    .iter()
                    .any(|span| span.content.contains("References · technical provenance"))
            })
            .unwrap_or_else(|| lines.len().saturating_sub(self.inner_height()))
    }

    fn content_lines(&self, width: usize) -> Vec<Line<'static>> {
        let width = width.max(1);
        let review = &self.review;
        let mut lines = Vec::new();

        // Answer first: status, brief headline and the non-certification note.
        lines.push(Line::styled(
            review.status.label().to_owned(),
            heading_style(),
        ));
        for line in wrap_words(&review.headline, width) {
            lines.push(Line::styled(line, Style::default()));
        }
        for line in wrap_words(WORKTREE_LIMITATION, width) {
            lines.push(Line::styled(line, theme::muted()));
        }

        lines.extend(field_lines(
            "",
            "Subject",
            &format!("{} · {}", review.subject.task, review.subject.owner),
            width,
        ));
        lines.extend(field_lines("", "Recorded", &review.human_time, width));
        if width < 70
            && let Some(incident) = review.incidents.iter().find(|incident| {
                incident
                    .later_attempts
                    .iter()
                    .any(|attempt| attempt.outcome == IncidentResult::Passed)
            })
        {
            let _ = incident;
            lines.extend(field_lines(
                "",
                "Attempts",
                "failed · passed · recovered attempt",
                width,
            ));
        }
        lines.extend(field_lines("", "Recovery", &review.recovery.label(), width));
        lines.extend(field_lines(
            "",
            "Reported target",
            &review.reported_target.label(),
            width,
        ));
        let cause = match &review.missing_cause {
            Some(cause) if cause.explanation.is_empty() => cause.label.clone(),
            Some(cause) => format!("{} — {}", cause.label, cause.explanation),
            None => "not recorded".into(),
        };
        lines.extend(field_lines("", "Missing cause", &cause, width));
        let recommended = match &review.recommended_check {
            Some(check) => match &check.category {
                Some(category) => format!("{category} · {}", check.text),
                None => check.text.clone(),
            },
            None => "not recorded".into(),
        };
        lines.extend(field_lines("", "Recommended check", &recommended, width));
        if review.coverage_partial {
            let note = review
                .coverage_note
                .clone()
                .unwrap_or_else(|| "partial history".into());
            lines.extend(field_lines(
                "",
                "Coverage",
                &format!("partial · {note}"),
                width,
            ));
        }

        // Checks: timing and artifact linkage are shown side by side.
        if review.checks.is_empty() {
            lines.extend(field_lines(
                "",
                "Checks",
                "no recorded check in the retained brief",
                width,
            ));
        } else {
            lines.push(Line::styled("Checks".to_owned(), heading_style()));
            for check in &review.checks {
                let heading = format!(
                    "  {} · {}{}",
                    check.category,
                    check_result_label(check.result),
                    if check.latest { " · latest" } else { "" }
                );
                for line in wrap_words(&heading, width) {
                    lines.push(Line::styled(line, Style::default()));
                }
                let timing_value =
                    format!("{} · Artifact linkage  {}", check.timing, check.linkage);
                lines.extend(field_lines("    ", "Timing", &timing_value, width));
            }
        }

        // Incidents: exact retained failure and recovery details.
        if !review.incidents.is_empty() {
            lines.push(Line::styled("Incidents".to_owned(), heading_style()));
            for (index, incident) in review.incidents.iter().enumerate() {
                lines.push(Line::styled(
                    format!(
                        "  Incident {} · {}",
                        index + 1,
                        incident_state_label(incident.state)
                    ),
                    Style::default(),
                ));
                let failure_value = format!(
                    "{} · {} · {}",
                    incident.human_time,
                    incident_outcome_label(incident.original_outcome),
                    incident.original_plain_language
                );
                lines.extend(field_lines("    ", "Failure", &failure_value, width));
                lines.extend(field_lines("    ", "Recovery", &incident.recovery, width));
                for (attempt_index, attempt) in incident.later_attempts.iter().enumerate() {
                    let value = format!(
                        "{} · {} · {}",
                        incident_outcome_label(attempt.outcome),
                        attempt.human_time,
                        attempt.plain_language
                    );
                    lines.extend(field_lines(
                        "    ",
                        &format!("Attempt {}", attempt_index + 1),
                        &value,
                        width,
                    ));
                }
                if incident.later_attempts_truncated {
                    lines.extend(field_lines(
                        "    ",
                        "Omitted",
                        "more linked attempts were truncated by the bound",
                        width,
                    ));
                }
                if !incident.evidence_lines.is_empty() {
                    lines.extend(field_lines(
                        "    ",
                        "Evidence",
                        &incident.evidence_lines.join(" · "),
                        width,
                    ));
                }
                if incident.evidence_truncated {
                    lines.extend(field_lines(
                        "    ",
                        "Omitted",
                        "additional evidence references were truncated by the bound",
                        width,
                    ));
                }
                if incident.exact_failure_available {
                    lines.extend(field_lines(
                        "    ",
                        "Exact retained failure",
                        "available",
                        width,
                    ));
                }
            }
        }

        // Existing routes and references sit after the answer and details.
        let mut actions = Vec::new();
        let primary = self.primary_action();
        if let Some(action) = &primary {
            actions.push(format!("Enter {}", action.label()));
        }
        if self.retained_failure_action().is_some()
            && !matches!(
                primary,
                Some(DecisionReviewAction::InspectRetainedFailure { .. })
            )
        {
            actions.push("N Inspect retained failure".into());
        }
        if self.review_action().is_some() {
            actions.push("V Review the work".into());
        }
        if self.work_log_action().is_some() {
            actions.push("2 Activity".into());
        }
        actions.push("# references".into());
        lines.extend(field_lines("", "Actions", &actions.join(" · "), width));

        if !self.show_provenance {
            lines.extend(field_lines(
                "",
                "References",
                "# show technical provenance",
                width,
            ));
        } else {
            lines.push(Line::styled(
                "References · technical provenance".to_owned(),
                heading_style(),
            ));
            if review.provenance.is_empty() {
                lines.extend(field_lines(
                    "  ",
                    "Provenance",
                    "no additional technical provenance recorded",
                    width,
                ));
            } else {
                for entry in &review.provenance {
                    lines.extend(field_lines("  ", &entry.label, &entry.value, width));
                }
            }
        }
        lines
    }
}

struct PreparedReview {
    review: DecisionReview,
    failure: Option<RetainedFailureRoute>,
}

fn prepare_review(input: &DecisionReviewInput) -> PreparedReview {
    let item = &input.item;
    let redactions = scope_redactions(&item.scope);
    let subject = DecisionReviewSubject {
        task: safe_label(&item.task, &redactions, SUBJECT_FALLBACK, MAX_SUBJECT_CELLS),
        owner: safe_label(&item.owner, &redactions, OWNER_FALLBACK, MAX_SUBJECT_CELLS),
    };
    let recorded_at = input
        .recorded_at_unix_ns
        .filter(|value| *value != 0)
        .or_else(|| item.observed_at_unix_ns.filter(|value| *value != 0));
    let human = human_time(recorded_at);
    let headline = safe_label(
        &input.headline,
        &redactions,
        HEADLINE_FALLBACK,
        MAX_TEXT_CELLS,
    );
    let missing_cause = input.missing_cause.as_ref().map(|cause| CauseView {
        label: safe_label(&cause.label, &redactions, "unspecified cause", 64),
        explanation: safe_text(&cause.explanation, &redactions, MAX_TEXT_CELLS).unwrap_or_default(),
    });
    let recommended_check = input
        .recommended_check
        .as_ref()
        .map(|check| RecommendedCheckView {
            category: check
                .category
                .as_deref()
                .and_then(|category| safe_text(category, &redactions, 48)),
            text: safe_label(
                &check.text,
                &redactions,
                "no specific check recorded",
                MAX_TEXT_CELLS,
            ),
        });

    let reported_target = match (&input.reported_target, input.target_access) {
        (None, _) => ReportedTargetView::NotRecorded,
        (Some(raw), TargetAccess::Allowed) => match safe_target(raw, &redactions) {
            Some(target) => ReportedTargetView::Allowed(target),
            None => ReportedTargetView::Withheld {
                reason: "not displayable safely",
            },
        },
        (Some(_), access) => ReportedTargetView::Withheld {
            reason: access.withheld_reason(),
        },
    };

    let recovery = derive_recovery(&input.incidents);
    let checks = input
        .checks
        .iter()
        .map(|check| build_check_view(check, &redactions))
        .collect::<Vec<_>>();

    let exact_evidences = input
        .incidents
        .iter()
        .map(|incident| exact_failure_evidence(&item.scope, incident))
        .collect::<Vec<_>>();
    let failure_index = exact_evidences
        .iter()
        .enumerate()
        .filter_map(|(index, evidence)| {
            evidence.as_ref().map(|evidence| {
                (
                    index,
                    evidence,
                    input.incidents[index].state == IncidentState::Unresolved,
                )
            })
        })
        .min_by_key(|(index, _, unresolved)| (u8::from(!*unresolved), *index))
        .map(|(index, evidence, _)| (index, evidence.clone()));
    let retained_failure = failure_index.map(|(incident_index, evidence)| RetainedFailureRoute {
        incident_index,
        evidence,
    });

    let incidents = input
        .incidents
        .iter()
        .enumerate()
        .map(|(index, incident)| {
            build_incident_view(
                incident,
                &item.scope,
                &redactions,
                exact_evidences[index].is_some(),
            )
        })
        .collect::<Vec<_>>();

    let review_available = input.review_available && item.scope.session_id.is_some();
    let work_log_available = input.work_log_available && item.scope.session_id.is_some();
    let coverage_note = input
        .coverage_note
        .as_deref()
        .and_then(|note| safe_text(note, &redactions, MAX_TEXT_CELLS));

    let mut review = DecisionReview {
        status: input.status,
        headline,
        subject,
        human_time: human,
        recovery,
        reported_target,
        missing_cause,
        recommended_check,
        checks,
        incidents,
        provenance: Vec::new(),
        coverage_partial: input.coverage_partial,
        coverage_note,
        limitations: input
            .limitations
            .iter()
            .filter_map(|limitation| safe_text(limitation, &redactions, MAX_TEXT_CELLS))
            .collect(),
        has_retained_failure: retained_failure.is_some(),
        review_available,
        work_log_available,
    };
    review.provenance = build_provenance(input, &review, &redactions);
    PreparedReview {
        review,
        failure: retained_failure,
    }
}

fn build_check_view(check: &ReviewCheckInput, redactions: &[String]) -> CheckView {
    let category = safe_label(&check.category, redactions, CHECK_FALLBACK, 64);
    let observed = check.observed_at_unix_ns.filter(|value| *value != 0);
    let observed_human = human_time(observed);
    let mut tags = vec![if check.latest {
        "latest recorded result"
    } else {
        "earlier recorded result"
    }];
    if check.stale {
        tags.push("stale after later change");
    }
    if check.ordering_unknown {
        tags.push("ordering uncertain");
    }
    let timing = format!("{} · {}", observed_human, tags.join(" · "));
    let artifact_label = check
        .artifact_label
        .as_deref()
        .and_then(|label| safe_text(label, redactions, MAX_LABEL_CELLS));
    let linkage = linkage_label(check.binding, artifact_label.as_deref());
    CheckView {
        category,
        result: check.result,
        observed_at_unix_ns: observed,
        human_time: observed_human,
        binding: check.binding,
        artifact_label,
        timing,
        linkage,
        latest: check.latest,
    }
}

fn linkage_label(binding: DecisionArtifactBinding, artifact: Option<&str>) -> String {
    match binding {
        DecisionArtifactBinding::SourceLinked => match artifact {
            Some(artifact) => format!("source-linked · exact recorded link to {artifact}"),
            None => "source-linked · exact recorded artifact link".into(),
        },
        DecisionArtifactBinding::OtherRevision => match artifact {
            Some(artifact) => format!("different revision · linked to {artifact}"),
            None => "different revision · not the reviewed artifact".into(),
        },
        DecisionArtifactBinding::Conflicting => {
            "conflicting or non-exact link · not an exact artifact match".into()
        }
        DecisionArtifactBinding::TimingOnly => "timing only · no exact artifact link".into(),
        DecisionArtifactBinding::Absent => "no recorded artifact link".into(),
    }
}

fn build_incident_view(
    incident: &ReviewIncidentInput,
    scope: &ExceptionScope,
    redactions: &[String],
    exact_failure_available: bool,
) -> IncidentView {
    let observed = incident
        .observed_at_unix_ns
        .filter(|value| *value != 0)
        .or_else(|| {
            incident
                .original_fact
                .observed_at_unix_ns
                .filter(|value| *value != 0)
        });
    let observed_human = human_time(observed);
    let original_plain_language = safe_label(
        &incident.original_plain_language,
        redactions,
        if incident.original_outcome == IncidentResult::Failed {
            "Recorded failed attempt."
        } else {
            "Recorded attempt."
        },
        MAX_TEXT_CELLS,
    );
    let later_attempts = incident
        .later_attempts
        .iter()
        .map(|attempt| AttemptView {
            outcome: attempt.outcome,
            human_time: human_time(attempt.observed_at_unix_ns.filter(|value| *value != 0)),
            plain_language: safe_label(
                &attempt.plain_language,
                redactions,
                if attempt.outcome == IncidentResult::Passed {
                    "Recorded later attempt passed."
                } else {
                    "Recorded later attempt."
                },
                MAX_TEXT_CELLS,
            ),
        })
        .collect::<Vec<_>>();
    let passing_attempts = later_attempts
        .iter()
        .filter(|attempt| attempt.outcome == IncidentResult::Passed)
        .count();
    let recovery = match incident.state {
        IncidentState::Unresolved => "unresolved · no linked later passing attempt".to_owned(),
        IncidentState::Recovered => match passing_attempts {
            0 => "recovered by a proven linked later attempt".to_owned(),
            1 => "recovered by 1 linked later passing attempt".to_owned(),
            count => format!("recovered by {count} linked later passing attempts"),
        },
    };
    let mut evidence_lines = Vec::new();
    if exact_failure_available {
        evidence_lines.push(format!(
            "Original failure · {}",
            human_time(
                incident
                    .original_fact
                    .observed_at_unix_ns
                    .filter(|value| *value != 0)
            )
        ));
    }
    let mut seen = Vec::new();
    for reference in incident
        .evidence
        .iter()
        .filter(|reference| scope_matches_fact(scope, &reference.fact))
    {
        let line = super::model::evidence_line(reference);
        if !seen.contains(&line) {
            seen.push(line.clone());
            evidence_lines.push(line);
        }
        if evidence_lines.len() >= 5 {
            break;
        }
    }
    IncidentView {
        state: incident.state,
        original_outcome: incident.original_outcome,
        human_time: observed_human,
        original_plain_language,
        recovery,
        later_attempts,
        later_attempts_truncated: incident.later_attempts_truncated,
        evidence_lines,
        evidence_truncated: incident.evidence_truncated,
        exact_failure_available,
    }
}

fn derive_recovery(incidents: &[ReviewIncidentInput]) -> RecoverySummary {
    let mut unresolved = 0_usize;
    let mut recovered = 0_usize;
    let mut passing_attempts = 0_usize;
    for incident in incidents {
        match incident.state {
            IncidentState::Unresolved => unresolved += 1,
            IncidentState::Recovered => {
                recovered += 1;
                passing_attempts += incident
                    .later_attempts
                    .iter()
                    .filter(|attempt| attempt.outcome == IncidentResult::Passed)
                    .count();
            }
        }
    }
    match (recovered, unresolved) {
        (0, 0) => RecoverySummary::NotRecorded,
        (0, _) => RecoverySummary::Unresolved,
        (_, 0) => RecoverySummary::Recovered { passing_attempts },
        (recovered, unresolved) => RecoverySummary::Mixed {
            recovered,
            unresolved,
        },
    }
}

fn push_provenance(
    entries: &mut Vec<ProvenanceEntryView>,
    redactions: &[String],
    label: &str,
    value: &str,
) {
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    entries.push(ProvenanceEntryView {
        label: safe_label(label, redactions, "Provenance", 64),
        value: safe_label(value, redactions, "not recorded", MAX_TEXT_CELLS),
    });
}

fn build_provenance(
    input: &DecisionReviewInput,
    review: &DecisionReview,
    redactions: &[String],
) -> Vec<ProvenanceEntryView> {
    let mut entries = Vec::new();
    push_provenance(
        &mut entries,
        redactions,
        "Decision status",
        &format!("{} ({})", review.status.label(), review.status.code()),
    );
    push_provenance(
        &mut entries,
        redactions,
        "Target access",
        input.target_access.code(),
    );
    push_provenance(
        &mut entries,
        redactions,
        "Recovery counts",
        &format!(
            "incidents={} · unresolved={} · recovered={}",
            input.incidents.len(),
            input
                .incidents
                .iter()
                .filter(|incident| incident.state == IncidentState::Unresolved)
                .count(),
            input
                .incidents
                .iter()
                .filter(|incident| incident.state == IncidentState::Recovered)
                .count()
        ),
    );
    push_provenance(
        &mut entries,
        redactions,
        "Current worktree",
        "not verified by retained evidence",
    );
    push_provenance(
        &mut entries,
        redactions,
        "Coverage",
        if review.coverage_partial {
            "partial"
        } else {
            "complete"
        },
    );
    // Exact technical references are deliberately behind the explicit `#`
    // provenance action (the ordinary view never paints them). Raw identifiers
    // here are the retained source/session/worker/turn/event references the
    // operator explicitly requested; no payload text is added.
    for reference in &input.item.technical_references {
        let label = reference.label.trim();
        let value = reference.value.trim();
        if label.is_empty() && value.is_empty() {
            continue;
        }
        entries.push(ProvenanceEntryView {
            label: safe_label(label, &[], "Reference", 64),
            value: safe_label(value, &[], "not recorded", MAX_TEXT_CELLS),
        });
    }
    for entry in &input.provenance {
        push_provenance(&mut entries, redactions, &entry.label, &entry.value);
    }
    for (index, check) in input.checks.iter().enumerate() {
        push_provenance(
            &mut entries,
            redactions,
            &format!("Check {}", index + 1),
            &format!(
                "result={} · binding={} · stale={} · ordering_unknown={} · latest={}",
                check_result_code(check.result),
                check.binding.as_str(),
                check.stale,
                check.ordering_unknown,
                check.latest
            ),
        );
    }
    for (index, incident) in input.incidents.iter().enumerate() {
        push_provenance(
            &mut entries,
            redactions,
            &format!("Incident {}", index + 1),
            &format!(
                "state={} · original={} · later_attempts={} · evidence_refs={} · exact_failure={}",
                incident_state_code(incident.state),
                incident_result_code(incident.original_outcome),
                incident.later_attempts.len(),
                incident.evidence.len(),
                exact_failure_evidence(&input.item.scope, incident).is_some()
            ),
        );
    }
    push_provenance(
        &mut entries,
        redactions,
        "Latest recorded fact",
        &format!(
            "{} · {}",
            safe_label(
                &input.item.latest_fact.summary,
                redactions,
                "recorded fact",
                MAX_LABEL_CELLS
            ),
            safe_label(
                &input.item.latest_fact.human_time,
                redactions,
                "time unavailable",
                64
            )
        ),
    );
    for note in &input.item.notes {
        if let Some(note) = safe_text(note, redactions, MAX_TEXT_CELLS) {
            entries.push(ProvenanceEntryView {
                label: "Recorded note".into(),
                value: note,
            });
        }
    }
    for limitation in &input.limitations {
        push_provenance(&mut entries, redactions, "Limitation", limitation);
    }
    entries
}

fn exact_failure_evidence(
    scope: &ExceptionScope,
    incident: &ReviewIncidentInput,
) -> Option<Vec<EvidenceReference>> {
    if incident.original_outcome != IncidentResult::Failed {
        return None;
    }
    if !scope_matches_fact(scope, &incident.original_fact) {
        return None;
    }
    let mut evidence = incident
        .evidence
        .iter()
        .filter(|reference| scope_matches_fact(scope, &reference.fact))
        .cloned()
        .collect::<Vec<_>>();
    if !evidence
        .iter()
        .any(|reference| same_fact(&reference.fact, &incident.original_fact))
    {
        evidence.insert(
            0,
            EvidenceReference {
                kind: EvidenceReferenceKind::Failure,
                fact: incident.original_fact.clone(),
                role: EvidenceReferenceRole::Primary,
            },
        );
    }
    evidence.truncate(MAX_INCIDENT_EVIDENCE_REFS);
    if evidence.is_empty() {
        None
    } else {
        Some(evidence)
    }
}

fn scope_matches_fact(scope: &ExceptionScope, fact: &FactRef) -> bool {
    fact.source_id.as_str() == scope.source_id.as_str()
        && clean_optional(fact.session_id.as_deref()) == clean_optional(scope.session_id.as_deref())
        && clean_optional(fact.worker_id.as_deref()) == clean_optional(scope.worker_id.as_deref())
        && clean_optional(fact.turn_id.as_deref()) == clean_optional(scope.turn_id.as_deref())
}

fn same_fact(left: &FactRef, right: &FactRef) -> bool {
    left.source_id == right.source_id
        && clean_optional(left.session_id.as_deref()) == clean_optional(right.session_id.as_deref())
        && clean_optional(left.worker_id.as_deref()) == clean_optional(right.worker_id.as_deref())
        && clean_optional(left.turn_id.as_deref()) == clean_optional(right.turn_id.as_deref())
        && clean_optional(left.operation_id.as_deref())
            == clean_optional(right.operation_id.as_deref())
        && left.event_id == right.event_id
        && left.revision == right.revision
}

fn clean_optional(value: Option<&str>) -> Option<&str> {
    value.filter(|part| !part.is_empty())
}

fn check_result_label(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Passed => "passed",
        CheckResult::Failed => "failed",
        CheckResult::Unknown => "result unknown",
    }
}

fn check_result_code(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Passed => "passed",
        CheckResult::Failed => "failed",
        CheckResult::Unknown => "unknown",
    }
}

fn incident_outcome_label(outcome: IncidentResult) -> &'static str {
    match outcome {
        IncidentResult::Failed => "failed",
        IncidentResult::Passed => "passed",
        IncidentResult::Unknown => "result unknown",
    }
}

fn incident_result_code(outcome: IncidentResult) -> &'static str {
    match outcome {
        IncidentResult::Failed => "failed",
        IncidentResult::Passed => "passed",
        IncidentResult::Unknown => "unknown",
    }
}

fn incident_state_label(state: IncidentState) -> &'static str {
    match state {
        IncidentState::Unresolved => "Unresolved",
        IncidentState::Recovered => "Recovered",
    }
}

fn incident_state_code(state: IncidentState) -> &'static str {
    match state {
        IncidentState::Unresolved => "unresolved",
        IncidentState::Recovered => "recovered",
    }
}

fn scope_redactions(scope: &ExceptionScope) -> Vec<String> {
    [
        Some(scope.source_id.as_str().to_owned()),
        scope.session_id.clone(),
        scope.worker_id.clone(),
        scope.turn_id.clone(),
    ]
    .into_iter()
    .flatten()
    .filter(|token| !token.is_empty())
    .collect()
}

fn collapse(raw: &str) -> String {
    raw.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn redact_opaque_token(token: &str) -> String {
    let trimmed = token.trim_matches(|character: char| !character.is_ascii_alphanumeric());
    if !trimmed.is_empty()
        && (crate::display_title::uuid(trimmed.as_bytes())
            || matches!(trimmed.len(), 32 | 64)
                && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return token.replace(trimmed, "…");
    }
    let mut output = String::with_capacity(token.len());
    let mut run = String::new();
    for character in token.chars() {
        if character.is_ascii_hexdigit() {
            run.push(character);
        } else {
            if run.len() >= 32 {
                output.push('…');
            } else {
                output.push_str(&run);
            }
            run.clear();
            output.push(character);
        }
    }
    if run.len() >= 32 {
        output.push('…');
    } else {
        output.push_str(&run);
    }
    output
}

fn redact(text: &str, redactions: &[String]) -> String {
    let mut redacted = text.to_owned();
    for token in redactions {
        if token.chars().count() >= 4 {
            redacted = redacted.replace(token.as_str(), "…");
        }
    }
    redacted
        .split_inclusive(char::is_whitespace)
        .map(|piece| {
            let body_len = piece.find(char::is_whitespace).unwrap_or(piece.len());
            let (body, whitespace) = piece.split_at(body_len);
            format!("{}{}", redact_opaque_token(body), whitespace)
        })
        .collect()
}

fn safe_text(raw: &str, redactions: &[String], max_cells: usize) -> Option<String> {
    let collapsed = collapse(raw);
    if collapsed.is_empty() {
        return None;
    }
    let redacted = redact(&collapsed, redactions);
    let trimmed = redacted.trim();
    if trimmed.is_empty() || trimmed == "…" {
        return None;
    }
    Some(theme::clip_cells(trimmed, max_cells))
}

fn safe_label(raw: &str, redactions: &[String], fallback: &str, max_cells: usize) -> String {
    safe_text(raw, redactions, max_cells).unwrap_or_else(|| fallback.to_owned())
}

fn safe_target(raw: &str, redactions: &[String]) -> Option<String> {
    let collapsed = collapse(raw);
    if collapsed.is_empty() {
        return None;
    }
    let absolute = collapsed.starts_with(['/', '\\'])
        || collapsed
            .chars()
            .nth(1)
            .is_some_and(|character| character == ':');
    let label_source = if absolute && collapsed.contains(['/', '\\']) {
        collapsed
            .rsplit(['/', '\\'])
            .find(|part| !part.trim().is_empty())?
            .trim()
            .to_owned()
    } else {
        collapsed
    };
    let label = safe_text(&label_source, redactions, 64)?;
    if matches!(
        label.as_str(),
        "…" | "Untitled task" | "Recorded run" | "Unknown runtime"
    ) {
        return None;
    }
    Some(label)
}

/// Word-aware bounded wrapping so narrow 60-column views stay readable without
/// splitting ordinary words in the middle. Overlong single tokens still fall
/// back to the shared grapheme cell wrapper.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0_usize;
    for word in text.split_whitespace() {
        let word_width = UnicodeWidthStr::width(word);
        let needed = if current.is_empty() {
            word_width
        } else {
            used + 1 + word_width
        };
        if needed <= width {
            if !current.is_empty() {
                current.push(' ');
                used += 1;
            }
            current.push_str(word);
            used += word_width;
            continue;
        }
        if word_width <= width {
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            current.push_str(word);
            used = word_width;
            continue;
        }
        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            used = 0;
        }
        let parts = theme::wrap_cells(word, width);
        let last = parts.len().saturating_sub(1);
        for (index, part) in parts.into_iter().enumerate() {
            if index == last {
                used = UnicodeWidthStr::width(part.as_str());
                current = part;
            } else {
                lines.push(part);
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn field_lines(indent: &str, label: &str, value: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let prefix = format!("{indent}{label}  ");
    let prefix_width = UnicodeWidthStr::width(prefix.as_str());
    if width <= prefix_width + 8 {
        let text = format!("{prefix}{value}");
        return wrap_words(&text, width)
            .into_iter()
            .map(|part| Line::styled(part, Style::default()))
            .collect();
    }
    let value_width = width - prefix_width;
    let parts = wrap_words(value, value_width);
    let mut lines = Vec::new();
    let padding = " ".repeat(prefix_width);
    for (index, part) in parts.into_iter().enumerate() {
        if index == 0 {
            lines.push(Line::from(vec![
                Span::styled(prefix.clone(), label_style()),
                Span::raw(part),
            ]));
        } else {
            lines.push(Line::styled(format!("{padding}{part}"), Style::default()));
        }
    }
    lines
}

fn draw_header(frame: &mut Frame, area: Rect, state: &DecisionReviewState) {
    let brand = " Agenturm · Decision review";
    let brand_width = brand.width() as u16;
    let [left, right] =
        Layout::horizontal([Constraint::Length(brand_width), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(brand).style(heading_style()), left);
    let status = format!("{} · retained evidence", state.review.status.label());
    if right.width > 1 {
        let text = theme::clip_cells(&status, usize::from(right.width.saturating_sub(1)));
        frame.render_widget(
            Paragraph::new(text).right_aligned().style(theme::muted()),
            right,
        );
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &DecisionReviewState) {
    let primary_label = state
        .primary_action()
        .map(|action| action.label())
        .unwrap_or_else(|| "open".into());
    let mut pairs: Vec<(&str, &str)> = vec![
        ("Esc", "back"),
        ("↑↓", "scroll"),
        ("Enter", primary_label.as_str()),
        ("#", "references"),
        ("V", "review"),
        ("2", "activity"),
    ];
    if state.retained_failure_action().is_some() {
        pairs.push(("N", "failure"));
    }
    let line = components::hints(area, &pairs, |_, _| {});
    frame.render_widget(Paragraph::new(line).style(theme::footer()), area);
}

/// Render the decision review into the frame. The caller should call
/// [`DecisionReviewState::set_viewport`] with the same area before navigation.
pub fn draw(frame: &mut Frame, state: &DecisionReviewState) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        area,
    );
    let header = Rect::new(area.x, area.y, area.width, 1);
    let footer = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    draw_header(frame, header, state);
    draw_footer(frame, footer, state);
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(2),
    );
    let inner_width = usize::from(body.width.saturating_sub(2)).max(1);
    let inner_height = usize::from(body.height.saturating_sub(2)).max(1);
    let all_lines = state.content_lines(inner_width);
    let max_start = all_lines.len().saturating_sub(inner_height);
    let start = state.scroll().min(max_start);
    let visible = all_lines
        .into_iter()
        .skip(start)
        .take(inner_height)
        .collect::<Vec<_>>();
    let title = format!(" Decision · {} ", state.review.status.label());
    frame.render_widget(Paragraph::new(visible).block(components::pane(title)), body);
}

#[cfg(test)]
pub(crate) fn test_marker_state() -> DecisionReviewState {
    tests::marker_state()
}

#[cfg(test)]
pub(crate) fn test_work_log_state(
    scope: ExceptionScope,
    snapshot: agenturm_kernel::ReadSnapshot,
) -> DecisionReviewState {
    tests::work_log_state(scope, snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_inbox::{
        InboxAvailability, InboxCatalog, InboxOwner, InboxOwnerKey, InboxRouteLookup,
    };
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::evidence_contracts::EvidenceReference;
    use agenturm_kernel::exception_candidates::{
        ExceptionCandidateId, ExceptionCategory, ExceptionIdentityAnchor, ExceptionKind,
        reduce_exception_candidates,
    };
    use agenturm_kernel::native_review::NativeRequestKind;
    use agenturm_kernel::work_summary::{
        CheckFact, CoverageState, EvidenceCoverage, FactRef, PendingRequestReason,
        PendingRequestSummary, SourceSessionKey, SourceSessionSummary, SummaryValue, TurnWorkerKey,
        VerificationStatus, VerificationSummary, WorkSummary, WorkSummaryScope,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const BASE_NS: u64 = 1_798_621_200_000_000_000;
    const SECOND_NS: u64 = 1_000_000_000;
    const SOURCE: &str = "harness.synthetic-review-source";

    fn at(seconds: u64) -> u64 {
        BASE_NS + seconds * SECOND_NS
    }

    fn source_id(value: &str) -> ExtensionId {
        ExtensionId::parse(value).expect("valid synthetic source id")
    }

    fn scope(session: &str, worker: Option<&str>, turn: Option<&str>) -> ExceptionScope {
        ExceptionScope {
            source_id: source_id(SOURCE),
            session_id: Some(session.to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
        }
    }

    fn fact(scope: &ExceptionScope, event: &str, observed: u64) -> FactRef {
        FactRef {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
            operation_id: None,
            event_id: event.to_owned(),
            revision: 0,
            observed_at_unix_ns: Some(observed),
            snapshot_id: Some(7.into()),
        }
    }

    fn review_item(scope: ExceptionScope, event: &str, task: &str) -> InboxItem {
        let evidence = vec![EvidenceReference {
            kind: EvidenceReferenceKind::Check,
            fact: fact(&scope, event, at(1)),
            role: EvidenceReferenceRole::Primary,
        }];
        InboxItem {
            id: ExceptionCandidateId {
                category: ExceptionCategory::ReadyForReview,
                kind: ExceptionKind::RecordedCheckFailed,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: event.to_owned(),
                    revision: 0,
                },
            },
            category: ExceptionCategory::ReadyForReview,
            kind: ExceptionKind::RecordedCheckFailed,
            scope,
            task: task.to_owned(),
            owner: "Agenturm · Codex".to_owned(),
            reason: "Check failed".to_owned(),
            latest_fact: super::super::model::InboxFact {
                kind: EvidenceReferenceKind::Check,
                role: EvidenceReferenceRole::Primary,
                summary: "Check failed".to_owned(),
                fact: Some(fact(
                    &ExceptionScope {
                        source_id: source_id(SOURCE),
                        session_id: Some("session-placeholder".into()),
                        worker_id: None,
                        turn_id: None,
                    },
                    event,
                    at(1),
                )),
                observed_at_unix_ns: Some(at(1)),
                human_time: human_time(Some(at(1))),
            },
            action: InboxAction {
                kind: InboxActionKind::InspectRecordedFailure,
                label: "Recorded failures".to_owned(),
                target: InboxActionTarget::RecordedFailure {
                    scope: ExceptionScope {
                        source_id: source_id(SOURCE),
                        session_id: Some("session-placeholder".into()),
                        worker_id: None,
                        turn_id: None,
                    },
                    evidence: evidence.clone(),
                },
                copy_only: false,
                recheck_before_handoff: false,
            },
            notes: Vec::new(),
            route_note: None,
            human_time: human_time(Some(at(1))),
            observed_at_unix_ns: Some(at(1)),
            snapshot_id: Some(7.into()),
            coverage_partial: false,
            evidence_truncated: false,
            evidence,
            technical_references: Vec::new(),
            native_return: super::super::model::InboxNativeReturn::Unknown,
        }
    }

    #[test]
    fn missing_or_redacted_subject_uses_recorded_run_fallback() {
        for raw in ["", SOURCE] {
            let item = review_item(scope("session-fallback", None, None), "event", raw);
            let prepared = prepare_review(&DecisionReviewInput::from_item(item));
            assert_eq!(prepared.review.subject.task, "Recorded run", "{raw:?}");
            assert!(!prepared.review.subject.task.contains("Untitled task"));
        }
    }

    fn simple_input(scope: ExceptionScope) -> DecisionReviewInput {
        let item = review_item(scope, "discovery-event", "Fix checkout");
        DecisionReviewInput::from_item(item)
            .with_status(DecisionAnswerStatus::Failed)
            .with_headline("Latest recorded check failed; completion is not supported.")
            .with_recorded_at(Some(at(10)))
            .with_reported_target("src/lib.rs", TargetAccess::Allowed)
            .with_missing_cause(
                "timing only",
                "No recorded artifact link ties the check to the reviewed artifact.",
            )
            .with_recommended_check(Some("test"), "Re-run test after the latest change.")
    }

    fn origin_place() -> DecisionPlace {
        DecisionPlace {
            view: super::super::InboxView::Queue,
            focus: super::super::DecisionFocus::Queue,
            selected: None,
            selected_owner: None,
            filter: super::super::InboxFilter::All,
            scroll: 0,
            detail_scroll: 0,
            show_references: false,
            order: Vec::new(),
            snapshot_id: None,
        }
    }

    fn open_state(input: DecisionReviewInput) -> DecisionReviewState {
        let mut review = DecisionReviewState::open(input, origin_place());
        review.set_viewport(80, 24);
        review
    }

    pub(super) fn work_log_state(
        scope: ExceptionScope,
        snapshot: agenturm_kernel::ReadSnapshot,
    ) -> DecisionReviewState {
        let mut item = review_item(scope, "work-log-event", "Fix checkout");
        item.snapshot_id = Some(snapshot);
        let input = DecisionReviewInput::from_item(item).with_work_log_available(true);
        open_state(input)
    }

    pub(super) fn marker_state() -> DecisionReviewState {
        open_state(simple_input(ExceptionScope {
            source_id: ExtensionId::parse("harness.fixture").unwrap(),
            session_id: Some("marker-session".into()),
            worker_id: None,
            turn_id: None,
        }))
    }

    fn rendered(state: &DecisionReviewState, width: u16, height: u16) -> String {
        let mut state = state.clone();
        state.set_viewport(width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, &state)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    // --- Navigation test helpers -----------------------------------------

    fn base_summary(scope: &ExceptionScope, observed: u64) -> WorkSummary {
        WorkSummary {
            contract_version: 1,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: scope.source_id.clone(),
                    session_id: scope.session_id.clone().unwrap_or_default(),
                },
                turn_worker: Some(TurnWorkerKey {
                    worker_id: scope.worker_id.clone(),
                    turn_id: scope.turn_id.clone(),
                }),
                snapshot_id: Some(7.into()),
            },
            task: SummaryValue::Unknown,
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Unknown,
                updated_at_unix_ns: Some(observed),
            },
            turn_worker: SummaryValue::Unknown,
            latest_action: SummaryValue::Unknown,
            pending_request: SummaryValue::Unknown,
            reported_changes: SummaryValue::Unknown,
            verification: SummaryValue::Unknown,
            outcome: SummaryValue::Unknown,
            usage: SummaryValue::Unknown,
            evidence_refs: Vec::new(),
            evidence_coverage: EvidenceCoverage {
                state: CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: Some(1),
                receipt_sequence: Some(1),
                snapshot_id: Some(7.into()),
                reasons: Vec::new(),
            },
        }
    }

    fn failed_check_summary(
        scope: &ExceptionScope,
        category: &str,
        event: &str,
        observed: u64,
    ) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Failed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(1),
            checks: vec![CheckFact {
                category: category.to_owned(),
                result: CheckResult::Failed,
                fact: fact(scope, event, observed),
            }],
            checks_truncated: false,
        });
        summary
    }

    fn pending_summary(scope: &ExceptionScope, event: &str, observed: u64) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.pending_request = SummaryValue::Known(PendingRequestSummary {
            kind: Some(NativeRequestKind::Approval),
            reason: PendingRequestReason::Approval,
            seen: Some(false),
            fact: fact(scope, event, observed),
        });
        summary
    }

    fn navigation_with_two_rows() -> (DecisionNavigation, ExceptionScope) {
        let older = scope("session-older-discovery", None, Some("turn-older"));
        let selected = scope("session-selected-decision", None, Some("turn-selected"));
        let summaries = vec![
            failed_check_summary(&older, "test", "event-older", at(5)),
            failed_check_summary(&selected, "test", "event-selected", at(30)),
        ];
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        let mut catalog = InboxCatalog::default();
        catalog.insert_source(SOURCE, "Codex");
        catalog.insert_owner(
            SOURCE,
            "session-older-discovery",
            None,
            InboxOwner::new(
                "Wrong first discovery event",
                Some("Agenturm"),
                "Codex",
                None,
            ),
        );
        catalog.insert_owner(
            SOURCE,
            "session-selected-decision",
            None,
            InboxOwner::new("Correct selected decision", Some("Agenturm"), "Codex", None),
        );
        let mut navigation = DecisionNavigation::from_reduction(
            &reduction,
            &catalog,
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        );
        navigation.set_viewport(80, 24);
        let key = DecisionOwnerKey::Owner(InboxOwnerKey::new(
            SOURCE,
            "session-selected-decision",
            None,
        ));
        assert!(navigation.select_owner(&key));
        (navigation, selected)
    }

    fn selected_item_input(navigation: &DecisionNavigation) -> DecisionReviewInput {
        let item = navigation.selected_item().cloned().expect("selected row");
        DecisionReviewInput::from_item(item)
            .with_status(DecisionAnswerStatus::Failed)
            .with_headline("Correct decision answer first.")
            .with_recorded_at(Some(at(30)))
            .with_missing_cause(
                "link missing",
                "No exact recorded artifact link is present.",
            )
            .with_recommended_check(Some("test"), "Inspect the failed test check.")
    }

    #[test]
    fn one_enter_opens_the_selected_decision_answer_before_the_timeline() {
        let (mut navigation, selected_scope) = navigation_with_two_rows();
        // B3 Enter routing opens the inspector return frame once.
        let key_event = navigation.handle_key(KeyCode::Enter);
        assert_eq!(key_event, crate::evidence_inbox::InboxEvent::OpenInspector);
        let input = selected_item_input(&navigation);
        let review = DecisionReviewState::open_from_navigation(&mut navigation, input)
            .expect("selected decision opens");
        assert_eq!(
            review.owner_key(),
            &DecisionOwnerKey::Owner(InboxOwnerKey::new(
                SOURCE,
                selected_scope.session_id.as_deref().unwrap(),
                None,
            ))
        );
        assert_eq!(review.review().subject.task, "Correct selected decision");
        assert_eq!(review.review().status, DecisionAnswerStatus::Failed);
        assert_eq!(review.review().headline, "Correct decision answer first.");
        let text = flat(&rendered(&review, 80, 24));
        assert!(text.contains("Correct selected decision"));
        assert!(text.contains("Correct decision answer first."));
        assert!(text.contains("Agenturm · Codex"));
        assert!(!text.contains("Wrong first discovery event"));
        let answer = text.find("Correct decision answer first.").unwrap();
        let timeline = text.find("Checks").unwrap();
        assert!(
            answer < timeline,
            "answer must appear before checks/timeline: {text}"
        );
    }

    #[test]
    fn mismatched_input_never_opens_another_decision() {
        let (mut navigation, _) = navigation_with_two_rows();
        let older_item = navigation
            .queue()
            .items()
            .find(|item| item.task == "Wrong first discovery event")
            .cloned()
            .expect("older row");
        let input = DecisionReviewInput::from_item(older_item);
        assert!(DecisionReviewState::open_from_navigation(&mut navigation, input).is_none());
        assert_eq!(navigation.view(), super::super::InboxView::Queue);
    }

    #[test]
    fn two_actions_reach_exact_retained_failure_not_first_discovery_event() {
        let (mut navigation, selected_scope) = navigation_with_two_rows();
        let mut input = selected_item_input(&navigation);
        let retained = fact(&selected_scope, "retained-failure-event", at(25));
        let incident = ReviewIncidentInput::new(
            IncidentState::Unresolved,
            IncidentResult::Failed,
            retained.clone(),
        )
        .with_observed_at(Some(at(25)))
        .with_original_plain_language("Recorded failed test attempt.");
        input = input.with_incidents(vec![incident]);

        // Action 1: one Enter from Home opens the correct decision.
        let state = DecisionReviewState::open_from_navigation(&mut navigation, input)
            .expect("selected decision opens");
        // Action 2: Enter in the review reaches the exact retained failure.
        let mut state = state;
        state.set_viewport(80, 24);
        let event = state.handle_key(KeyCode::Enter);
        let DecisionReviewEvent::Activate(DecisionReviewAction::InspectRetainedFailure {
            request,
            incident_index,
        }) = event
        else {
            panic!("expected exact retained failure activation, got {event:?}");
        };
        assert_eq!(incident_index, 0);
        assert_eq!(request.candidate_id, state.item_id);
        assert_eq!(request.scope, selected_scope);
        let InboxActionTarget::RecordedFailure { scope, evidence } = &request.action.target else {
            panic!("expected recorded failure target");
        };
        assert_eq!(*scope, selected_scope);
        assert!(
            evidence
                .iter()
                .any(|reference| reference.fact.event_id == "retained-failure-event"),
            "failure evidence must include the exact retained failure fact: {evidence:?}"
        );
        assert!(
            evidence
                .iter()
                .all(|reference| reference.fact.event_id != "event-selected"
                    && reference.fact.event_id != "discovery-event"),
            "failure target must not fall back to the first discovery event: {evidence:?}"
        );
        // N is the same explicit second action.
        let n_event = state.handle_key(KeyCode::Char('N'));
        assert!(matches!(
            n_event,
            DecisionReviewEvent::Activate(DecisionReviewAction::InspectRetainedFailure { .. })
        ));
    }

    #[test]
    fn misplaced_failure_scope_is_not_offered_as_exact() {
        let item = review_item(
            scope("session-scope", None, Some("turn-scope")),
            "event",
            "Task",
        );
        let other_scope = scope("session-scope", Some("other-worker"), Some("turn-scope"));
        let misplaced = ReviewIncidentInput::new(
            IncidentState::Unresolved,
            IncidentResult::Failed,
            fact(&other_scope, "other-worker-failure", at(20)),
        );
        let input = DecisionReviewInput::from_item(item).with_incidents(vec![misplaced]);
        let mut state = open_state(input);
        assert!(!state.review().has_retained_failure);
        assert!(state.retained_failure_action().is_none());
        assert_eq!(
            state.handle_key(KeyCode::Char('n')),
            DecisionReviewEvent::None
        );
    }

    #[test]
    fn escape_returns_the_exact_b3_origin_and_restores_navigation() {
        let (mut navigation, selected_scope) = navigation_with_two_rows();
        navigation.set_filter(super::super::InboxFilter::ReadyForReview);
        navigation.toggle_references();
        let origin_owner = navigation
            .selected_owner()
            .cloned()
            .expect("selected owner");
        let origin_id = navigation.selected_id().cloned().expect("selected id");
        let input = selected_item_input(&navigation);
        let state = DecisionReviewState::open_from_navigation(&mut navigation, input)
            .expect("opens from navigation");
        assert_eq!(state.origin_owner(), Some(&origin_owner));
        assert_eq!(state.origin().selected.as_ref(), Some(&origin_id));
        assert_eq!(
            state.origin().filter,
            super::super::InboxFilter::ReadyForReview
        );
        assert!(state.origin().show_references);

        let mut state = state;
        let event = state.handle_key(KeyCode::Esc);
        let DecisionReviewEvent::ReturnToOrigin { origin } = event else {
            panic!("Esc must return the captured origin, got {event:?}");
        };
        assert_eq!(origin.selected_owner.as_ref(), Some(&origin_owner));
        assert!(state.restore_origin(&mut navigation));
        assert_eq!(navigation.view(), super::super::InboxView::Queue);
        assert_eq!(navigation.selected_id(), Some(&origin_id));
        assert_eq!(
            navigation.filter(),
            super::super::InboxFilter::ReadyForReview
        );
        assert!(navigation.show_references());
        assert_eq!(
            navigation.selected_item().map(|item| item.scope.clone()),
            Some(selected_scope)
        );
    }

    #[test]
    fn narrow_sizes_render_the_answer_and_scroll_to_details() {
        let workspace_scope = scope("session-narrow", None, Some("turn-narrow"));
        let mut input = simple_input(workspace_scope.clone()).with_checks(vec![
            ReviewCheckInput::new(
                "test",
                CheckResult::Failed,
                Some(at(20)),
                DecisionArtifactBinding::SourceLinked,
            )
            .with_artifact_label("git_commit revision rev-42 (producer_declared)"),
        ]);
        let incident = ReviewIncidentInput::new(
            IncidentState::Unresolved,
            IncidentResult::Failed,
            fact(&workspace_scope, "failure-event", at(25)),
        )
        .with_observed_at(Some(at(25)))
        .with_original_plain_language("Recorded failed test attempt.")
        .with_evidence(vec![EvidenceReference {
            kind: EvidenceReferenceKind::Failure,
            fact: fact(&workspace_scope, "failure-event", at(25)),
            role: EvidenceReferenceRole::Primary,
        }]);
        input = input.with_incidents(vec![incident]);
        input = input.with_coverage(true, Some("page truncated"));
        let mut state = open_state(input);
        state.set_viewport(60, 18);
        let narrow = flat(&rendered(&state, 60, 18));
        for expected in [
            "Failed",
            "Fix checkout",
            "Agenturm · Codex",
            human_time(Some(at(10))).as_str(),
            "unresolved · no linked later passing attempt",
            "src/lib.rs",
            "timing only",
            "Re-run test after the latest change.",
            "checkout not verified",
        ] {
            assert!(
                narrow.contains(expected),
                "60x18 missing {expected:?}: {narrow}"
            );
        }
        // Scrolling reaches incident details at 60x18.
        state.handle_key(KeyCode::End);
        let bottom = flat(&rendered(&state, 60, 18));
        assert!(
            bottom.contains("Incidents") || bottom.contains("Actions"),
            "bottom should expose incidents/actions: {bottom}"
        );
        // Toggling references exposes technical provenance one action deeper.
        state.handle_key(KeyCode::Char('#'));
        state.handle_key(KeyCode::End);
        let provenance = flat(&rendered(&state, 60, 18));
        assert!(provenance.contains("technical provenance"));

        // 80x24 shows timing and artifact linkage beside each other.
        let state_wide = open_state(
            simple_input(scope("session-wide", None, Some("turn-wide"))).with_checks(vec![
                ReviewCheckInput::new(
                    "test",
                    CheckResult::Failed,
                    Some(at(20)),
                    DecisionArtifactBinding::TimingOnly,
                ),
            ]),
        );
        let wide = flat(&rendered(&state_wide, 80, 24));
        assert!(
            wide.contains(&format!(
                "Timing {} · latest recorded result · Artifact linkage timing only · no exact artifact link",
                human_time(Some(at(20)))
            )),
            "expected timing and artifact linkage together: {wide}"
        );
    }

    #[test]
    fn denied_output_hides_the_reported_target() {
        let secret = "secret-target-42";
        let input = simple_input(scope("session-denied", None, Some("turn-denied")))
            .with_reported_target(secret, TargetAccess::PermissionDenied);
        let state = open_state(input);
        assert_eq!(
            state.review().reported_target,
            ReportedTargetView::Withheld {
                reason: "permission denied"
            }
        );
        let text = rendered(&state, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("Reported target not shown · permission denied"));
        assert!(!flat_text.contains(secret));
        assert!(!format!("{:?}", state).contains(secret));

        let uncaptured = open_state(
            simple_input(scope("session-uncaptured", None, Some("turn-uncaptured")))
                .with_reported_target(secret, TargetAccess::OutputNotCaptured),
        );
        let flat_uncaptured = flat(&rendered(&uncaptured, 60, 18));
        assert!(flat_uncaptured.contains("output not captured"));
        assert!(!flat_uncaptured.contains(secret));

        // Allowed output still sanitizes path and identifier-shaped content.
        let allowed = open_state(
            simple_input(scope("session-allowed", None, Some("turn-allowed")))
                .with_reported_target("/home/private/plan.md", TargetAccess::Allowed),
        );
        assert_eq!(
            allowed.review().reported_target,
            ReportedTargetView::Allowed("plan.md".into())
        );
        let flat_allowed = flat(&rendered(&allowed, 80, 24));
        assert!(flat_allowed.contains("plan.md"));
        assert!(!flat_allowed.contains("/home/private"));
    }

    #[test]
    fn raw_identifiers_and_opaque_payloads_never_render() {
        let raw_scope = ExceptionScope {
            source_id: source_id("source-raw-secret-9"),
            session_id: Some("session-raw-secret-8".into()),
            worker_id: Some("worker-raw-secret-7".into()),
            turn_id: Some("turn-raw-secret-6".into()),
        };
        let uuid = "bce737f5-19c9-4eb8-88b2-364d2bb58c31";
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut item = review_item(raw_scope.clone(), "event-raw-secret-5", "Fix checkout");
        item.notes = vec!["Coverage note for session-raw-secret-8".into()];
        item.technical_references = vec![agenturm_kernel::MetricRow {
            label: "Event".into(),
            value: "event-raw-secret-5".into(),
        }];
        let input = DecisionReviewInput::from_item(item)
            .with_status(DecisionAnswerStatus::Failed)
            .with_headline(format!(
                "Failed in session-raw-secret-8 with source-raw-secret-9 {uuid} {hex}"
            ))
            .with_missing_cause("cause", "worker-raw-secret-7 turn-raw-secret-6")
            .with_provenance("Evidence", "turn-raw-secret-6");
        let mut state = open_state(input);
        let ordinary = rendered(&state, 80, 24);
        state.handle_key(KeyCode::Char('#'));
        let provenance = rendered(&state, 80, 24);
        for forbidden in [
            "source-raw-secret-9",
            "session-raw-secret-8",
            "worker-raw-secret-7",
            "turn-raw-secret-6",
            "event-raw-secret-5",
            "op-raw-secret",
            uuid,
            hex,
        ] {
            assert!(
                !flat(&ordinary).contains(forbidden),
                "raw identifier {forbidden:?} leaked into ordinary view: {}",
                flat(&ordinary)
            );
        }
        // The explicit `#` technical-references view exposes retained exact
        // technical references supplied for provenance (never ordinary-view
        // content), while input headline/cause/provenance secrets and opaque
        // UUID/hex tokens stay withheld.
        let provenance_flat = flat(&provenance);
        assert!(provenance_flat.contains("event-raw-secret-5"));
        for forbidden in [
            "source-raw-secret-9",
            "session-raw-secret-8",
            "worker-raw-secret-7",
            "turn-raw-secret-6",
            "op-raw-secret",
            uuid,
            hex,
        ] {
            assert!(
                !provenance_flat.contains(forbidden),
                "raw identifier {forbidden:?} leaked: {provenance_flat}"
            );
        }
    }

    #[test]
    fn technical_provenance_is_one_action_deeper() {
        let workspace_scope = scope("session-provenance", None, Some("turn-provenance"));
        let input = simple_input(workspace_scope).with_provenance(
            "Evidence basis",
            "recorded link basis from saved observations",
        );
        let mut state = open_state(input);
        let ordinary = flat(&rendered(&state, 80, 24));
        assert!(ordinary.contains("# show technical provenance"));
        assert!(!ordinary.contains("Evidence basis"));
        assert!(!ordinary.contains("binding=source_linked"));

        assert_eq!(
            state.handle_key(KeyCode::Char('#')),
            DecisionReviewEvent::None
        );
        let deeper = flat(&rendered(&state, 80, 24));
        assert!(deeper.contains("References · technical provenance"));
        assert!(deeper.contains("Evidence basis recorded link basis from saved observations"));
        assert!(deeper.contains("Current worktree not verified by retained evidence"));

        assert_eq!(
            state.handle_key(KeyCode::Char('#')),
            DecisionReviewEvent::None
        );
        let hidden_again = flat(&rendered(&state, 80, 24));
        assert!(!hidden_again.contains("References · technical provenance"));
    }

    #[test]
    fn existing_review_and_work_log_are_typed_actions() {
        let workspace_scope = scope("session-routes", None, Some("turn-routes"));
        let input = simple_input(workspace_scope.clone());
        let mut state = open_state(input);
        assert!(state.review().review_available);
        assert!(state.review().work_log_available);

        let DecisionReviewEvent::Activate(DecisionReviewAction::OpenReview { request }) =
            state.handle_key(KeyCode::Char('v'))
        else {
            panic!("V must offer the existing Review route");
        };
        assert_eq!(
            request.action.kind,
            InboxActionKind::InspectReviewChronology
        );
        let InboxActionTarget::ReviewChronology {
            scope: review_scope,
            ..
        } = &request.action.target
        else {
            panic!("expected review chronology target");
        };
        assert_eq!(*review_scope, workspace_scope);

        let DecisionReviewEvent::Activate(DecisionReviewAction::OpenWorkLog { target }) =
            state.handle_key(KeyCode::Char('2'))
        else {
            panic!("2 must offer the existing Activity route");
        };
        assert_eq!(target.scope, workspace_scope);
        assert_eq!(target.snapshot_id, Some(7.into()));

        let text = flat(&rendered(&state, 80, 24));
        assert!(text.contains("V Review the work"));
        assert!(text.contains("2 Activity"));
        assert!(text.contains("# references"));

        let unavailable = open_state(
            simple_input(scope("session-no-routes", None, Some("turn-no-routes")))
                .with_review_available(false)
                .with_work_log_available(false),
        );
        assert!(unavailable.review_action().is_none());
        assert!(unavailable.work_log_action().is_none());
    }

    #[test]
    fn recovery_status_comes_from_exact_incidents_and_pass_never_certifies_worktree() {
        let workspace_scope = scope("session-recovery", None, Some("turn-recovery"));
        let recovered = ReviewIncidentInput::new(
            IncidentState::Recovered,
            IncidentResult::Failed,
            fact(&workspace_scope, "failed-attempt", at(20)),
        )
        .with_observed_at(Some(at(20)))
        .with_later_attempts(vec![ReviewAttemptInput::new(
            IncidentResult::Passed,
            Some(at(30)),
            "Recorded check attempt passed.",
        )])
        .with_evidence(vec![EvidenceReference {
            kind: EvidenceReferenceKind::Failure,
            fact: fact(&workspace_scope, "failed-attempt", at(20)),
            role: EvidenceReferenceRole::Primary,
        }]);
        let state = open_state(
            simple_input(workspace_scope)
                .with_status(DecisionAnswerStatus::RecordedRevisionPass)
                .with_headline(
                    "Recorded check passed for the reviewed revision; retained evidence only.",
                )
                .with_incidents(vec![recovered]),
        );
        assert_eq!(
            state.review().recovery,
            RecoverySummary::Recovered {
                passing_attempts: 1
            }
        );
        assert!(!state.review().current_worktree_verified());
        assert!(!state.review().certifies_current_worktree());
        let text = flat(&rendered(&state, 80, 24));
        assert!(text.contains("recovered by 1 linked later passing attempt"));
        assert!(text.contains("Recovered"));
        assert!(text.contains("Recorded check passed"));
        assert!(text.contains("checkout not verified"));
        assert!(!text.contains("current worktree verified"));
        assert!(text.contains("Exact retained failure available"));
    }

    #[test]
    fn text_entry_focus_and_non_plain_chords_do_not_activate_actions() {
        let workspace_scope = scope("session-input", None, Some("turn-input"));
        let mut state = open_state(simple_input(workspace_scope));
        let enter = KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE);
        assert_eq!(
            state.handle_key_event(enter, true),
            DecisionReviewEvent::None
        );
        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), crossterm::event::KeyModifiers::CONTROL);
        assert_eq!(
            state.handle_key_event(ctrl_v, false),
            DecisionReviewEvent::None
        );
        assert!(matches!(
            state.handle_key_event(enter, false),
            DecisionReviewEvent::Activate(_)
        ));
    }

    #[test]
    fn below_minimum_size_renders_resize_notice_without_panicking() {
        let workspace_scope = scope("session-small", None, Some("turn-small"));
        let state = open_state(simple_input(workspace_scope));
        let text = flat(&rendered(&state, 59, 17));
        assert!(text.contains("60×18 or larger"));
    }
}
