//! Plain-language decision copy for the evidence review inbox.
//!
//! This module maps typed ER contracts (`ExceptionCandidate`/`ExceptionDetail`,
//! `RevisionVerdict`, `CheckResult`, `CaptureState`, `EvidenceBasis`,
//! `ChangeEvidence`, explicit availability and typed native-route state) to one
//! terse reason, an explicit availability statement and one next step.
//!
//! Safety rules enforced by construction:
//! - No input string is interpolated into operator copy; every detail value is
//!   a closed static label, so raw identifiers, paths, commands and payload
//!   text cannot leak through this mapper.
//! - Reported edits are never described as confirmed writes. Only a recorded
//!   `ChangeEvidence::VerifiedMutation` maps to a confirmed-write label.
//! - A recorded pass describes retained evidence only and never claims the
//!   current work files or an independent check were verified.
//! - The ambiguous label "Ready" is never produced; states describe what is
//!   available and what the operator can do next.
//! - Technical details stay in `DecisionCopy::details`, which the caller shows
//!   only behind an explicit expand toggle (`#`).

use agenturm_kernel::evidence_contracts::{
    CaptureClassCoverage, CaptureReason, CaptureState, EvidenceBasis,
};
use agenturm_kernel::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateCoverage, ExceptionDetail, ExceptionKind,
};
use agenturm_kernel::revision_verification::RevisionVerdict;
use agenturm_kernel::work_summary::{
    ActionResult, ChangeEvidence, CheckResult, CoverageReason, CoverageState, PendingRequestReason,
    VerificationStatus, WorkActionKind,
};

use super::model::InboxNativeReturn;
use super::{InboxAvailability, InboxPresentation, InboxUnauthorizedReason};

/// Provenance of a work change. Reported edits and confirmed writes are
/// deliberately separate values and separate wording.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditProvenance {
    ReportedEdit,
    ReportedTarget,
    AttemptedFileOperation,
    ConfirmedWrite,
    Unknown,
}

impl EditProvenance {
    /// Map a typed ER change-evidence class to its operator provenance. Only
    /// `VerifiedMutation` is a confirmed write.
    pub fn from_evidence(evidence: ChangeEvidence) -> Self {
        match evidence {
            ChangeEvidence::ReportedEdit => Self::ReportedEdit,
            ChangeEvidence::ReportedTarget => Self::ReportedTarget,
            ChangeEvidence::AttemptedFileOperation => Self::AttemptedFileOperation,
            ChangeEvidence::VerifiedMutation => Self::ConfirmedWrite,
            ChangeEvidence::Unknown => Self::Unknown,
        }
    }

    /// Safe full label used in the expandable detail section.
    pub fn label(self) -> &'static str {
        match self {
            Self::ReportedEdit => "Reported edit · not a confirmed write",
            Self::ReportedTarget => "Reported file targets · not confirmed writes",
            Self::AttemptedFileOperation => "Attempted file operation · not a confirmed write",
            Self::ConfirmedWrite => "Confirmed write · verified mutation recorded",
            Self::Unknown => "Change provenance unknown · not a confirmed write",
        }
    }

    pub fn is_reported_edit(self) -> bool {
        matches!(self, Self::ReportedEdit)
    }

    pub fn is_confirmed_write(self) -> bool {
        matches!(self, Self::ConfirmedWrite)
    }

    /// Short noun phrase for reason/availability templates. Only
    /// `ConfirmedWrite` names a confirmed write.
    fn change_term(self) -> &'static str {
        match self {
            Self::ReportedEdit => "reported edit",
            Self::ReportedTarget => "reported change",
            Self::AttemptedFileOperation => "attempted file operation",
            Self::ConfirmedWrite => "confirmed write",
            Self::Unknown => "change",
        }
    }

    /// Clause explaining whether the change is a confirmed write.
    fn write_clause(self) -> &'static str {
        match self {
            Self::ReportedEdit => "the later edit is reported, not a confirmed write",
            Self::ReportedTarget => "the later change is reported, not a confirmed write",
            Self::AttemptedFileOperation => "the later operation is not a confirmed write",
            Self::ConfirmedWrite => "the later write is backed by a recorded verified mutation",
            Self::Unknown => "the later change's write status is not recorded",
        }
    }
}

/// One expandable technical detail line. Both sides are closed static labels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionDetail {
    pub label: &'static str,
    pub value: &'static str,
}

/// Operator-facing decision copy for one typed evidence subject.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionCopy {
    /// Short plain-language status. Never the ambiguous label "Ready".
    pub status: &'static str,
    /// Terse reason understandable without opening technical detail.
    pub reason: String,
    /// Explicit availability of evidence or an outcome.
    pub availability: String,
    /// One safe next step. Never executes or guarantees anything.
    pub next_step: String,
    /// Separate reported-edit/confirmed-write provenance, when a change fact is
    /// in scope.
    pub edit: Option<EditProvenance>,
    /// Technical facts shown only behind an explicit expand action.
    pub details: Vec<DecisionDetail>,
}

impl DecisionCopy {
    /// Render the expandable section as plain lines.
    pub fn expanded_lines(&self) -> Vec<String> {
        self.details
            .iter()
            .map(|detail| format!("{}: {}", detail.label, detail.value))
            .collect()
    }
}

/// Typed facts for one decision. `candidate` is required; the remaining fields
/// are optional enrichments produced by existing ER reductions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionInput<'a> {
    pub candidate: &'a ExceptionCandidate,
    pub revision_verdict: Option<RevisionVerdict>,
    pub check_result: Option<CheckResult>,
    pub capture_state: Option<CaptureState>,
    pub capture_reasons: &'a [CaptureReason],
    pub evidence_basis: Option<EvidenceBasis>,
    pub change_evidence: Option<ChangeEvidence>,
    pub route: InboxNativeReturn,
    pub history_truncated: bool,
    /// True for the bounded first-paint summary where checks and verification
    /// have not been loaded yet. Completion copy must stay explicitly pending
    /// instead of claiming that no check result exists.
    pub evidence_pending: bool,
}

impl<'a> DecisionInput<'a> {
    pub fn new(candidate: &'a ExceptionCandidate) -> Self {
        Self {
            candidate,
            revision_verdict: None,
            check_result: None,
            capture_state: None,
            capture_reasons: &[],
            evidence_basis: None,
            change_evidence: None,
            route: InboxNativeReturn::Unknown,
            history_truncated: false,
            evidence_pending: false,
        }
    }

    pub fn with_revision(mut self, verdict: RevisionVerdict) -> Self {
        self.revision_verdict = Some(verdict);
        self
    }

    pub fn with_check_result(mut self, result: CheckResult) -> Self {
        self.check_result = Some(result);
        self
    }

    pub fn with_capture_state(mut self, state: CaptureState) -> Self {
        self.capture_state = Some(state);
        self
    }

    pub fn with_capture_reasons(mut self, reasons: &'a [CaptureReason]) -> Self {
        self.capture_reasons = reasons;
        self
    }

    pub fn with_evidence_basis(mut self, basis: EvidenceBasis) -> Self {
        self.evidence_basis = Some(basis);
        self
    }

    pub fn with_change_evidence(mut self, evidence: ChangeEvidence) -> Self {
        self.change_evidence = Some(evidence);
        self
    }

    pub fn with_route(mut self, route: InboxNativeReturn) -> Self {
        self.route = route;
        self
    }

    pub fn with_truncated_history(mut self, truncated: bool) -> Self {
        self.history_truncated = truncated;
        self
    }

    pub fn with_evidence_pending(mut self, pending: bool) -> Self {
        self.evidence_pending = pending;
        self
    }
}

impl DecisionCopy {
    /// Map one candidate with no extra enrichments.
    pub fn for_candidate(candidate: &ExceptionCandidate) -> Self {
        Self::from_input(&DecisionInput::new(candidate))
    }

    /// Map typed ER facts to decision copy.
    pub fn from_input(input: &DecisionInput<'_>) -> Self {
        let mut copy = match input.candidate.kind {
            ExceptionKind::PendingRequest => pending_copy(input),
            ExceptionKind::AgentRunning => running_copy(input),
            ExceptionKind::AgentFailed => DecisionCopy {
                status: "Failed",
                reason: "The run recorded a failure.".into(),
                availability: "The failure is recorded in saved evidence.".into(),
                next_step: "Inspect the failure before deciding the next step.".into(),
                edit: None,
                details: vec![detail("Kind", "agent failed"), detail("Outcome", "failed")],
            },
            ExceptionKind::AgentInterrupted => DecisionCopy {
                status: "Interrupted",
                reason: "The run was interrupted before completion.".into(),
                availability:
                    "The interruption is recorded in saved evidence; completion is not recorded."
                        .into(),
                next_step: "Inspect the interruption record before deciding the next step.".into(),
                edit: None,
                details: vec![
                    detail("Kind", "agent interrupted"),
                    detail("Outcome", "interrupted"),
                ],
            },
            ExceptionKind::RecordedCheckFailed => recorded_check_failed_copy(input),
            ExceptionKind::RecordedToolFailed => recorded_tool_failed_copy(input),
            ExceptionKind::AgentCompleted | ExceptionKind::AgentCompletedWithStaleCheck => {
                completed_copy(input)
            }
            ExceptionKind::IncompleteSummaryCoverage => summary_coverage_copy(input),
            ExceptionKind::IncompleteCaptureCoverage => capture_coverage_copy(input),
        };
        apply_common_details(&mut copy, input);
        copy
    }

    /// Plain-language copy for explicit inbox availability. `Ready` is mapped
    /// to an explicit availability statement instead of the ambiguous label
    /// "Ready".
    pub fn for_availability(availability: &InboxAvailability) -> Self {
        match availability {
            InboxAvailability::Ready => DecisionCopy {
                status: "Review available",
                reason: "Saved evidence is available for review.".into(),
                availability: "Saved evidence is available in this view.".into(),
                next_step: "Select a run and open it to review.".into(),
                edit: None,
                details: vec![detail("Availability", "saved evidence available")],
            },
            InboxAvailability::Loading => DecisionCopy {
                status: "Loading",
                reason: "Saved evidence is still loading.".into(),
                availability: "Saved evidence is not shown yet.".into(),
                next_step: "Wait for loading to finish, or go back.".into(),
                edit: None,
                details: vec![detail("Availability", "loading")],
            },
            InboxAvailability::Unauthorized { reason } => match reason {
                InboxUnauthorizedReason::PermissionDenied => DecisionCopy {
                    status: "Permission denied",
                    reason: "This review scope is not available because permission was denied."
                        .into(),
                    availability: "No saved evidence is shown for this scope.".into(),
                    next_step:
                        "Use existing grant controls or go back; this view does not widen access."
                            .into(),
                    edit: None,
                    details: vec![detail("Availability", "permission denied")],
                },
                InboxUnauthorizedReason::SourceUnavailable => DecisionCopy {
                    status: "Source unavailable",
                    reason: "The source could not be read for this review scope.".into(),
                    availability: "No saved evidence is available from this source right now."
                        .into(),
                    next_step: "Refresh or go back; saved records are unchanged.".into(),
                    edit: None,
                    details: vec![detail("Availability", "source unavailable")],
                },
                InboxUnauthorizedReason::Withheld => DecisionCopy {
                    status: "Evidence withheld",
                    reason: "The evidence is withheld at this boundary.".into(),
                    availability: "The evidence cannot be shown in this view.".into(),
                    next_step: "Go back; this view cannot widen disclosure.".into(),
                    edit: None,
                    details: vec![detail("Availability", "evidence withheld")],
                },
            },
        }
    }

    /// Plain-language copy for derived queue presentation states.
    pub fn for_presentation(presentation: InboxPresentation) -> Self {
        match presentation {
            InboxPresentation::Ready => Self::for_availability(&InboxAvailability::Ready),
            InboxPresentation::Loading => Self::for_availability(&InboxAvailability::Loading),
            InboxPresentation::Unauthorized { reason } => {
                Self::for_availability(&InboxAvailability::Unauthorized { reason })
            }
            InboxPresentation::Empty => DecisionCopy {
                status: "No runs need review",
                reason: "No recorded runs currently need attention.".into(),
                availability: "Saved evidence has no open review items.".into(),
                next_step: "Go back to Agents; the view refreshes with new evidence.".into(),
                edit: None,
                details: vec![detail("Presentation", "empty")],
            },
            InboxPresentation::FilterEmpty => DecisionCopy {
                status: "No runs in this filter",
                reason: "This filter has no matching runs.".into(),
                availability: "Saved evidence for other filters is still available.".into(),
                next_step: "Press 0 to show all runs.".into(),
                edit: None,
                details: vec![detail("Presentation", "filter empty")],
            },
            InboxPresentation::Partial => DecisionCopy {
                status: "Partial history",
                reason: "Some history is partial or truncated.".into(),
                availability: "Only partial saved evidence is available.".into(),
                next_step: "Press R to reload, or Esc to go back to Agents.".into(),
                edit: None,
                details: vec![detail("Presentation", "partial history")],
            },
        }
    }
}

/// Direct typed mapping for capture state and reasons without a candidate.
pub fn copy_for_capture_state(state: CaptureState, reasons: &[CaptureReason]) -> DecisionCopy {
    capture_copy(CaptureSummary {
        state,
        evidence_state: CoverageState::Complete,
        page_truncated: false,
        collection_truncated: false,
        classes_truncated: false,
        classes: &[],
        reasons,
        history_truncated: false,
    })
}

fn detail(label: &'static str, value: &'static str) -> DecisionDetail {
    DecisionDetail { label, value }
}

fn set_detail(details: &mut Vec<DecisionDetail>, label: &'static str, value: &'static str) {
    if let Some(existing) = details.iter_mut().find(|detail| detail.label == label) {
        existing.value = value;
    } else {
        details.push(detail(label, value));
    }
}

fn pending_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let (request_reason, request_kind, seen) = match &input.candidate.detail {
        ExceptionDetail::PendingRequest { reason, kind, seen } => (*reason, *kind, *seen),
        _ => (PendingRequestReason::Recorded, None, None),
    };
    let reason = match request_reason {
        PendingRequestReason::Approval => "The agent is waiting for your approval.",
        PendingRequestReason::UserInput => "The agent is waiting for your input.",
        PendingRequestReason::Recorded => "The agent is waiting for your reply.",
    };
    let next_step = if input.route.offers_verified_live_target() {
        "Return to the agent to respond."
    } else if input.route.allows_copy_fallback() {
        "Copy the resume text; no live terminal was verified."
    } else {
        "Read the request in saved evidence before responding."
    };
    let mut details = vec![
        detail("Kind", "pending request"),
        detail(
            "Request",
            match request_reason {
                PendingRequestReason::Approval => "approval",
                PendingRequestReason::UserInput => "user input",
                PendingRequestReason::Recorded => "reply",
            },
        ),
    ];
    if let Some(kind) = request_kind {
        set_detail(
            &mut details,
            "Request type",
            match kind {
                agenturm_kernel::native_review::NativeRequestKind::Approval => "approval",
                agenturm_kernel::native_review::NativeRequestKind::UserInput => "user input",
            },
        );
    }
    if let Some(seen) = seen {
        set_detail(
            &mut details,
            "Request status",
            if seen {
                "still open"
            } else {
                "not marked seen"
            },
        );
    }
    DecisionCopy {
        status: "Needs your response",
        reason: reason.into(),
        availability: "The request is recorded in saved evidence; no answer is recorded.".into(),
        next_step: next_step.into(),
        edit: None,
        details,
    }
}

fn running_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let next_step = if input.route.offers_verified_live_target() {
        "Return to the agent."
    } else {
        "Inspect the current turn; no outcome is recorded yet."
    };
    DecisionCopy {
        status: "Working",
        reason: "The run is recorded as working.".into(),
        availability: "The run is recorded as working; no outcome is recorded yet.".into(),
        next_step: next_step.into(),
        edit: None,
        details: vec![
            detail("Kind", "agent running"),
            detail("Outcome", "running"),
        ],
    }
}

fn recorded_check_failed_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let category = match &input.candidate.detail {
        ExceptionDetail::RecordedCheckFailed { category } => category.as_deref(),
        _ => None,
    };
    let (reason, category_detail) = match category {
        Some("test") => ("The recorded test check failed.", "test"),
        Some("lint") => ("The recorded lint check failed.", "lint"),
        Some("build") => ("The recorded build check failed.", "build"),
        _ => ("A recorded check failed.", "other"),
    };
    DecisionCopy {
        status: "Check failed",
        reason: reason.into(),
        availability: "A failed check is recorded in saved evidence.".into(),
        next_step: "Inspect the recorded failure before retrying or accepting the work.".into(),
        edit: None,
        details: vec![
            detail("Kind", "recorded check failed"),
            detail("Check category", category_detail),
            detail("Check result", "failed"),
        ],
    }
}

fn recorded_tool_failed_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let (action_kind, result) = match &input.candidate.detail {
        ExceptionDetail::RecordedToolFailed {
            action_kind,
            result,
        } => (*action_kind, Some(*result)),
        _ => (WorkActionKind::Tool, None),
    };
    let (label, detail_label) = match action_kind {
        WorkActionKind::Command => ("command", "command"),
        WorkActionKind::FileOperation => ("file operation", "file operation"),
        WorkActionKind::FileEdit => ("file edit", "file edit"),
        WorkActionKind::FileChange => ("file change", "file change"),
        WorkActionKind::Mcp => ("MCP call", "MCP call"),
        WorkActionKind::Permission => ("permission check", "permission check"),
        _ => ("tool", "tool"),
    };
    let reason = if detail_label == "tool" {
        "A recorded tool action failed.".to_owned()
    } else {
        format!("The recorded {label} failed.")
    };
    let result_label = result.map_or("failed", action_result_label);
    DecisionCopy {
        status: "Tool failed",
        reason,
        availability: "A failed tool action is recorded in saved evidence.".into(),
        next_step: "Inspect the recorded failure before deciding the next step.".into(),
        edit: None,
        details: vec![
            detail("Kind", "recorded tool failed"),
            detail("Action kind", detail_label),
            detail("Action result", result_label),
        ],
    }
}

fn completed_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let edit = input.change_evidence.map(EditProvenance::from_evidence);
    if input.evidence_pending {
        return DecisionCopy {
            status: "Check pending",
            reason: "Checks and verification are still loading for this completed run.".into(),
            availability: "Indexed lifecycle summary only; checks are not loaded yet.".into(),
            next_step: "Wait for the evidence check before relying on completion.".into(),
            edit,
            details: vec![
                detail("Kind", "agent completed"),
                detail("Check result", "pending"),
            ],
        };
    }
    let stale = matches!(
        input.candidate.kind,
        ExceptionKind::AgentCompletedWithStaleCheck
    ) || matches!(
        &input.candidate.detail,
        ExceptionDetail::Completed {
            verification: VerificationStatus::Stale,
            ..
        }
    ) || matches!(
        input.revision_verdict,
        Some(RevisionVerdict::PassedBeforeLaterChange)
    );
    if stale {
        return stale_after_pass_copy(edit);
    }
    if let Some(verdict) = input.revision_verdict {
        return revision_copy(verdict, edit);
    }
    if let Some(result) = input.check_result {
        return check_result_copy(result, edit);
    }
    let verification = match &input.candidate.detail {
        ExceptionDetail::Completed { verification, .. } => *verification,
        _ => VerificationStatus::Unknown,
    };
    match verification {
        VerificationStatus::Passed => check_result_copy(CheckResult::Passed, edit),
        VerificationStatus::Failed => check_result_copy(CheckResult::Failed, edit),
        VerificationStatus::Stale => stale_after_pass_copy(edit),
        VerificationStatus::Unknown => DecisionCopy {
            status: "Check not recorded",
            reason: "The run completed, but no check result is recorded.".into(),
            availability: "Saved evidence records completion without a check result.".into(),
            next_step: "Review the work and reported changes; no check result is implied.".into(),
            edit,
            details: vec![
                detail("Kind", "agent completed"),
                detail("Check result", "not recorded"),
            ],
        },
    }
}

fn stale_after_pass_copy(edit: Option<EditProvenance>) -> DecisionCopy {
    let term = edit.map_or("change", EditProvenance::change_term);
    let clause = edit.map_or(
        "the later change's write status is not recorded",
        EditProvenance::write_clause,
    );
    DecisionCopy {
        status: "Review needed",
        reason: format!("A recorded check passed before a later {term}."),
        availability: format!(
            "The check predates a later {term}; timing alone does not confirm which revision was checked, and {clause}."
        ),
        next_step: "Review the earlier check and the later change before accepting the work."
            .into(),
        edit,
        details: vec![
            detail("Kind", "check passed before later change"),
            detail("Revision verdict", "passed before later change"),
        ],
    }
}

fn revision_copy(verdict: RevisionVerdict, edit: Option<EditProvenance>) -> DecisionCopy {
    let (status, reason, availability, next_step) = match verdict {
        RevisionVerdict::PassedForRecordedRevision => (
            "Check passed for recorded revision",
            "A recorded check passed for the same recorded revision.",
            "Retained evidence only; this does not verify the current work files.",
            "Review the recorded check and reported changes before deciding.",
        ),
        RevisionVerdict::PassedBeforeLaterChange => {
            return stale_after_pass_copy(edit);
        }
        RevisionVerdict::FailedForRecordedRevision => (
            "Check failed",
            "A recorded check failed for the same recorded revision.",
            "A failed check is recorded for the recorded revision.",
            "Inspect the recorded failure before accepting the work.",
        ),
        RevisionVerdict::NoApplicableCheckRecorded => (
            "No check recorded",
            "No applicable check was recorded for this run.",
            "Saved evidence records work facts without a check result.",
            "Review the work and recorded changes; no check result is implied.",
        ),
        RevisionVerdict::RevisionOrCoverageUnknown => (
            "Verification unknown",
            "The checked revision or its coverage is unknown.",
            "Revision-aware verification is incomplete; do not treat it as passed.",
            "Review the available evidence or open capture diagnostics; do not assume a pass.",
        ),
    };
    DecisionCopy {
        status,
        reason: reason.into(),
        availability: availability.into(),
        next_step: next_step.into(),
        edit,
        details: vec![
            detail("Kind", "completed run"),
            detail("Revision verdict", revision_verdict_label(verdict)),
        ],
    }
}

fn check_result_copy(result: CheckResult, edit: Option<EditProvenance>) -> DecisionCopy {
    let (status, reason, availability, next_step) = match result {
        CheckResult::Passed => (
            "Check passed",
            "A recorded check passed.",
            "Retained check evidence is available; this does not verify the current work files.",
            "Review the recorded check and reported changes before deciding.",
        ),
        CheckResult::Failed => (
            "Check failed",
            "A recorded check failed.",
            "A failed check is recorded in saved evidence.",
            "Inspect the recorded failure before accepting the work.",
        ),
        CheckResult::Unknown => (
            "Check result unknown",
            "A check was recorded but its result is unknown.",
            "Saved evidence does not record whether the check passed.",
            "Review the available evidence or open capture diagnostics; do not assume a pass.",
        ),
    };
    DecisionCopy {
        status,
        reason: reason.into(),
        availability: availability.into(),
        next_step: next_step.into(),
        edit,
        details: vec![
            detail("Kind", "completed run"),
            detail("Check result", check_result_label(result)),
        ],
    }
}

fn summary_coverage_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let ExceptionCandidateCoverage::Summary {
        state,
        page_truncated,
        collection_truncated,
        reasons,
    } = &input.candidate.coverage
    else {
        return DecisionCopy {
            status: "Coverage needs attention",
            reason: "Coverage details are not recorded for this view.".into(),
            availability: "Saved evidence availability is unknown.".into(),
            next_step: "Open capture diagnostics to inspect coverage.".into(),
            edit: None,
            details: vec![detail("Coverage", "unavailable")],
        };
    };
    let page_truncated = *page_truncated
        || input.history_truncated
        || reasons.contains(&CoverageReason::EarlierObservationsOmitted);
    let collection_truncated =
        *collection_truncated || reasons.contains(&CoverageReason::CollectionLimitReached);
    let mut copy = if page_truncated {
        truncated_copy(
            "Older observations were omitted by the page limit.",
            "Only the retained page is available; earlier history is missing.",
            "Review the available records; omitted history cannot be inferred.",
        )
    } else if collection_truncated {
        truncated_copy(
            "The collection limit was reached; newer records may be missing.",
            "Only part of the collected history is available; some records may be missing.",
            "Review the available records; missing history cannot be inferred.",
        )
    } else {
        match state {
            CoverageState::Complete => DecisionCopy {
                status: "Coverage complete",
                reason: "Recorded evidence coverage is complete.".into(),
                availability: "Saved evidence is available for this view.".into(),
                next_step: "Review the saved evidence.".into(),
                edit: None,
                details: vec![detail("Kind", "summary coverage")],
            },
            CoverageState::Partial => DecisionCopy {
                status: "Evidence partial",
                reason: "Only part of the recorded summary evidence is available.".into(),
                availability: "The saved summary evidence is partial.".into(),
                next_step: "Review the available evidence or open capture diagnostics.".into(),
                edit: None,
                details: vec![detail("Kind", "summary coverage")],
            },
            CoverageState::Unknown => DecisionCopy {
                status: "Coverage unknown",
                reason: "Summary evidence coverage is unknown.".into(),
                availability: "Saved evidence does not say whether the summary is complete.".into(),
                next_step: "Open capture diagnostics; do not assume coverage is complete.".into(),
                edit: None,
                details: vec![detail("Kind", "summary coverage")],
            },
            CoverageState::Withheld => DecisionCopy {
                status: "Evidence withheld",
                reason: "Summary evidence coverage is withheld at this boundary.".into(),
                availability: "The withheld evidence cannot be shown in this view.".into(),
                next_step: "Go back; this view cannot widen disclosure.".into(),
                edit: None,
                details: vec![detail("Kind", "summary coverage")],
            },
            CoverageState::NotApplicable => DecisionCopy {
                status: "Coverage not applicable",
                reason: "No additional summary coverage applies to this scope.".into(),
                availability: "Saved evidence is available for this view.".into(),
                next_step: "Review the saved evidence.".into(),
                edit: None,
                details: vec![detail("Kind", "summary coverage")],
            },
        }
    };
    set_detail(
        &mut copy.details,
        "Coverage state",
        coverage_state_label(*state),
    );
    if page_truncated {
        set_detail(&mut copy.details, "History truncated", "page limit");
    }
    if collection_truncated {
        set_detail(&mut copy.details, "History truncated", "collection limit");
    }
    for reason in reasons {
        match reason {
            CoverageReason::EarlierObservationsOmitted => {
                set_detail(&mut copy.details, "Older observations omitted", "yes")
            }
            CoverageReason::CollectionLimitReached => {
                set_detail(&mut copy.details, "Collection limit reached", "yes")
            }
            CoverageReason::PendingStatusUnknown => {
                set_detail(&mut copy.details, "Pending status unknown", "yes")
            }
        }
    }
    copy
}

fn truncated_copy(reason: &str, availability: &str, next_step: &str) -> DecisionCopy {
    DecisionCopy {
        status: "History truncated",
        reason: reason.into(),
        availability: availability.into(),
        next_step: next_step.into(),
        edit: None,
        details: vec![detail("Kind", "coverage limit")],
    }
}

struct CaptureSummary<'a> {
    state: CaptureState,
    evidence_state: CoverageState,
    page_truncated: bool,
    collection_truncated: bool,
    classes_truncated: bool,
    classes: &'a [CaptureClassCoverage],
    reasons: &'a [CaptureReason],
    history_truncated: bool,
}

fn capture_coverage_copy(input: &DecisionInput<'_>) -> DecisionCopy {
    let ExceptionCandidateCoverage::Capture {
        state,
        evidence_state,
        page_truncated,
        collection_truncated,
        classes_truncated,
        classes,
        reasons,
    } = &input.candidate.coverage
    else {
        return copy_for_capture_state(
            input.capture_state.unwrap_or(CaptureState::Unknown),
            input.capture_reasons,
        );
    };
    let reasons = if input.capture_reasons.is_empty() {
        reasons.as_slice()
    } else {
        input.capture_reasons
    };
    capture_copy(CaptureSummary {
        state: input.capture_state.unwrap_or(*state),
        evidence_state: *evidence_state,
        page_truncated: *page_truncated,
        collection_truncated: *collection_truncated,
        classes_truncated: *classes_truncated,
        classes,
        reasons,
        history_truncated: input.history_truncated,
    })
}

fn capture_copy(summary: CaptureSummary<'_>) -> DecisionCopy {
    let class_reason = |reason: CaptureReason| {
        summary.reasons.contains(&reason)
            || summary
                .classes
                .iter()
                .any(|class| class.reasons.contains(&reason))
    };
    let page_truncated = summary.page_truncated || summary.history_truncated;
    let collection_truncated = summary.collection_truncated;
    let mut copy = if class_reason(CaptureReason::PermissionDenied) {
        DecisionCopy {
            status: "Capture permission denied",
            reason: "The source denied permission to capture this evidence.".into(),
            availability: "This evidence is not available; no new grant is created here.".into(),
            next_step: "Review existing grant controls or go back; permission is not changed here."
                .into(),
            edit: None,
            details: vec![detail("Kind", "capture coverage")],
        }
    } else if class_reason(CaptureReason::MetadataOnly)
        || summary.state == CaptureState::MetadataOnly
    {
        DecisionCopy {
            status: "Output not captured",
            reason: "Only metadata was recorded; the raw output is missing.".into(),
            availability: "The output is not available in saved evidence.".into(),
            next_step: "Open capture diagnostics; capture is not retried automatically.".into(),
            edit: None,
            details: vec![
                detail("Kind", "capture coverage"),
                detail("Output captured", "no (metadata only)"),
            ],
        }
    } else if class_reason(CaptureReason::CollectorDelayed) {
        DecisionCopy {
            status: "Capture delayed",
            reason: "The collector is delayed; recorded data may be out of date.".into(),
            availability: "Saved evidence is partial and may not include recent activity.".into(),
            next_step: "Refresh to collect newer evidence; saved snapshots stay unchanged.".into(),
            edit: None,
            details: vec![
                detail("Kind", "capture coverage"),
                detail("Collector delayed", "yes"),
            ],
        }
    } else if class_reason(CaptureReason::SourceUnavailable)
        || class_reason(CaptureReason::SourceReadFailed)
    {
        DecisionCopy {
            status: "Source unavailable",
            reason: "The source could not be read, so evidence is missing.".into(),
            availability: "No current evidence is available from this source.".into(),
            next_step: "Refresh or go back; saved records stay unchanged.".into(),
            edit: None,
            details: vec![
                detail("Kind", "capture coverage"),
                detail("Source readable", "no"),
            ],
        }
    } else if class_reason(CaptureReason::UnsupportedBySource)
        || summary.state == CaptureState::Unsupported
    {
        DecisionCopy {
            status: "Capture not supported",
            reason: "This source does not capture this evidence class.".into(),
            availability: "The output is not available from this source.".into(),
            next_step: "Review the available evidence; capture is not available here.".into(),
            edit: None,
            details: vec![
                detail("Kind", "capture coverage"),
                detail("Capture supported", "no"),
            ],
        }
    } else if class_reason(CaptureReason::RevisionLinkageUnavailable) {
        DecisionCopy {
            status: "Revision not recorded",
            reason: "The artifact revision was not recorded.".into(),
            availability: "Revision-aware verification is unavailable.".into(),
            next_step: "Review the available evidence; do not assume the check applies.".into(),
            edit: None,
            details: vec![
                detail("Kind", "capture coverage"),
                detail("Revision linkage", "unavailable"),
            ],
        }
    } else if class_reason(CaptureReason::BackfillLimited)
        || class_reason(CaptureReason::PageLimited)
        || class_reason(CaptureReason::CollectionLimited)
        || page_truncated
        || collection_truncated
    {
        truncated_copy(
            "Older history was omitted by a capture limit.",
            "Only the retained history is available; earlier records are missing.",
            "Review the available records; omitted history cannot be inferred.",
        )
    } else {
        match summary.state {
            CaptureState::Captured => DecisionCopy {
                status: "Evidence captured",
                reason: "Recorded evidence was captured for this scope.".into(),
                availability: "Saved evidence is available for review.".into(),
                next_step: "Review the saved evidence.".into(),
                edit: None,
                details: vec![detail("Kind", "capture coverage")],
            },
            CaptureState::Partial => DecisionCopy {
                status: "Evidence partial",
                reason: "Only part of the recorded evidence is available.".into(),
                availability: "The saved evidence is partial.".into(),
                next_step: "Review the available evidence or open capture diagnostics.".into(),
                edit: None,
                details: vec![detail("Kind", "capture coverage")],
            },
            CaptureState::MetadataOnly => DecisionCopy {
                status: "Output not captured",
                reason: "Only metadata was recorded; the raw output is missing.".into(),
                availability: "The output is not available in saved evidence.".into(),
                next_step: "Open capture diagnostics; capture is not retried automatically.".into(),
                edit: None,
                details: vec![
                    detail("Kind", "capture coverage"),
                    detail("Output captured", "no (metadata only)"),
                ],
            },
            CaptureState::Unsupported => DecisionCopy {
                status: "Capture not supported",
                reason: "This source does not capture this evidence class.".into(),
                availability: "The output is not available from this source.".into(),
                next_step: "Review the available evidence; capture is not available here.".into(),
                edit: None,
                details: vec![detail("Kind", "capture coverage")],
            },
            CaptureState::Unavailable => DecisionCopy {
                status: "Capture unavailable",
                reason: "Capture is unavailable for this scope.".into(),
                availability: "The evidence is not available in this view.".into(),
                next_step: "Open capture diagnostics or go back.".into(),
                edit: None,
                details: vec![detail("Kind", "capture coverage")],
            },
            CaptureState::Unknown => DecisionCopy {
                status: "Capture status unknown",
                reason: "The capture status is unknown.".into(),
                availability: "Saved evidence does not say what was captured.".into(),
                next_step: "Open capture diagnostics; do not assume capture is complete.".into(),
                edit: None,
                details: vec![detail("Kind", "capture coverage")],
            },
        }
    };
    set_detail(
        &mut copy.details,
        "Capture state",
        capture_state_label(summary.state),
    );
    set_detail(
        &mut copy.details,
        "Evidence coverage",
        coverage_state_label(summary.evidence_state),
    );
    set_detail(
        &mut copy.details,
        "Output captured",
        match summary.state {
            CaptureState::Captured => "yes",
            CaptureState::Partial => "partial",
            CaptureState::MetadataOnly => "no (metadata only)",
            CaptureState::Unsupported => "not supported",
            CaptureState::Unavailable => "unavailable",
            CaptureState::Unknown => "unknown",
        },
    );
    if !summary.classes.is_empty() || summary.classes_truncated {
        let classes_complete = !summary.classes_truncated
            && summary
                .classes
                .iter()
                .all(|class| class.state == CaptureState::Captured);
        set_detail(
            &mut copy.details,
            "Capture classes complete",
            if classes_complete { "yes" } else { "no" },
        );
    }
    if page_truncated {
        set_detail(&mut copy.details, "History truncated", "page limit");
    }
    if collection_truncated {
        set_detail(&mut copy.details, "History truncated", "collection limit");
    }
    if summary.classes_truncated {
        set_detail(&mut copy.details, "Capture classes truncated", "yes");
    }
    for reason in summary.reasons {
        apply_capture_reason_detail(&mut copy.details, *reason);
    }
    for class in summary.classes {
        for reason in &class.reasons {
            apply_capture_reason_detail(&mut copy.details, *reason);
        }
    }
    copy
}

fn apply_capture_reason_detail(details: &mut Vec<DecisionDetail>, reason: CaptureReason) {
    let (label, value) = match reason {
        CaptureReason::MetadataOnly => ("Metadata only", "yes"),
        CaptureReason::UnsupportedBySource => ("Unsupported by source", "yes"),
        CaptureReason::SourceUnavailable => ("Source unavailable", "yes"),
        CaptureReason::PermissionDenied => ("Permission denied", "yes"),
        CaptureReason::CollectorDelayed => ("Collector delayed", "yes"),
        CaptureReason::SourceReadFailed => ("Source read failed", "yes"),
        CaptureReason::BackfillLimited => ("Backfill limited", "yes"),
        CaptureReason::PageLimited => ("Page limit reached", "yes"),
        CaptureReason::CollectionLimited => ("Collection limit reached", "yes"),
        CaptureReason::RevisionLinkageUnavailable => ("Revision linkage unavailable", "yes"),
        CaptureReason::Unknown => ("Capture status", "unknown"),
    };
    set_detail(details, label, value);
}

fn apply_common_details(copy: &mut DecisionCopy, input: &DecisionInput<'_>) {
    if copy.edit.is_none()
        && let Some(evidence) = input.change_evidence
    {
        copy.edit = Some(EditProvenance::from_evidence(evidence));
    }
    if let Some(edit) = copy.edit {
        set_detail(&mut copy.details, "Edit provenance", edit.label());
    }
    if let Some(verdict) = input.revision_verdict {
        set_detail(
            &mut copy.details,
            "Revision verdict",
            revision_verdict_label(verdict),
        );
    }
    if let Some(result) = input.check_result {
        set_detail(
            &mut copy.details,
            "Check result",
            check_result_label(result),
        );
    }
    if let Some(state) = input.capture_state {
        set_detail(
            &mut copy.details,
            "Capture state",
            capture_state_label(state),
        );
        if state != CaptureState::Captured {
            let note = format!("Capture is {} for this scope.", capture_state_phrase(state));
            if !copy.availability.contains(note.as_str()) {
                copy.availability.push(' ');
                copy.availability.push_str(&note);
            }
        }
    }
    if let Some(basis) = input.evidence_basis {
        set_detail(&mut copy.details, "Evidence basis", basis_label(basis));
        if basis != EvidenceBasis::Recorded {
            let note = basis_availability(basis);
            if !copy.availability.contains(note) {
                copy.availability.push(' ');
                copy.availability.push_str(note);
            }
        }
    }
    if matches!(
        input.candidate.kind,
        ExceptionKind::PendingRequest | ExceptionKind::AgentRunning
    ) && let Some(note) = input.route.limitation_note()
    {
        set_detail(&mut copy.details, "Native route", note);
    }
    let truncated = coverage_truncated(input.candidate);
    if (truncated || input.history_truncated)
        && !matches!(
            input.candidate.kind,
            ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage
        )
    {
        set_detail(&mut copy.details, "History truncated", "yes");
        let note = "Some history was omitted by a bound.";
        if !copy.availability.contains(note) {
            copy.availability.push(' ');
            copy.availability.push_str(note);
        }
    }
}

fn coverage_truncated(candidate: &ExceptionCandidate) -> bool {
    match &candidate.coverage {
        ExceptionCandidateCoverage::Summary {
            page_truncated,
            collection_truncated,
            reasons,
            ..
        } => {
            *page_truncated
                || *collection_truncated
                || reasons.contains(&CoverageReason::EarlierObservationsOmitted)
                || reasons.contains(&CoverageReason::CollectionLimitReached)
        }
        ExceptionCandidateCoverage::Capture {
            page_truncated,
            collection_truncated,
            classes_truncated,
            reasons,
            classes,
            ..
        } => {
            *page_truncated
                || *collection_truncated
                || *classes_truncated
                || reasons.iter().any(|reason| {
                    matches!(
                        reason,
                        CaptureReason::BackfillLimited
                            | CaptureReason::PageLimited
                            | CaptureReason::CollectionLimited
                    )
                })
                || classes.iter().any(|class| {
                    class.reasons.iter().any(|reason| {
                        matches!(
                            reason,
                            CaptureReason::BackfillLimited
                                | CaptureReason::PageLimited
                                | CaptureReason::CollectionLimited
                        )
                    })
                })
        }
    }
}

fn revision_verdict_label(verdict: RevisionVerdict) -> &'static str {
    match verdict {
        RevisionVerdict::PassedForRecordedRevision => "passed for recorded revision",
        RevisionVerdict::PassedBeforeLaterChange => "passed before later change",
        RevisionVerdict::FailedForRecordedRevision => "failed for recorded revision",
        RevisionVerdict::NoApplicableCheckRecorded => "no applicable check recorded",
        RevisionVerdict::RevisionOrCoverageUnknown => "revision or coverage unknown",
    }
}

fn check_result_label(result: CheckResult) -> &'static str {
    match result {
        CheckResult::Passed => "passed",
        CheckResult::Failed => "failed",
        CheckResult::Unknown => "unknown",
    }
}

fn action_result_label(result: ActionResult) -> &'static str {
    match result {
        ActionResult::Started => "started",
        ActionResult::Succeeded => "succeeded",
        ActionResult::Passed => "passed",
        ActionResult::Failed => "failed",
        ActionResult::Interrupted => "interrupted",
        ActionResult::Completed => "completed",
        ActionResult::Recorded => "recorded",
        ActionResult::Denied => "denied",
        ActionResult::Unknown => "unknown",
    }
}

fn coverage_state_label(state: CoverageState) -> &'static str {
    match state {
        CoverageState::Complete => "complete",
        CoverageState::Partial => "partial",
        CoverageState::Unknown => "unknown",
        CoverageState::Withheld => "withheld",
        CoverageState::NotApplicable => "not applicable",
    }
}

fn capture_state_label(state: CaptureState) -> &'static str {
    match state {
        CaptureState::Captured => "captured",
        CaptureState::Partial => "partial",
        CaptureState::MetadataOnly => "metadata only",
        CaptureState::Unsupported => "unsupported",
        CaptureState::Unavailable => "unavailable",
        CaptureState::Unknown => "unknown",
    }
}

fn capture_state_phrase(state: CaptureState) -> &'static str {
    match state {
        CaptureState::Captured => "complete",
        CaptureState::Partial => "partial",
        CaptureState::MetadataOnly => "metadata only",
        CaptureState::Unsupported => "not supported",
        CaptureState::Unavailable => "unavailable",
        CaptureState::Unknown => "unknown",
    }
}

fn basis_label(basis: EvidenceBasis) -> &'static str {
    match basis {
        EvidenceBasis::Recorded => "recorded",
        EvidenceBasis::InferredFromScope => "inferred from scope",
        EvidenceBasis::Unknown => "unknown",
        EvidenceBasis::Withheld => "withheld",
    }
}

fn basis_availability(basis: EvidenceBasis) -> &'static str {
    match basis {
        EvidenceBasis::Recorded => "Artifact linkage is recorded.",
        EvidenceBasis::InferredFromScope => {
            "Artifact linkage is only inferred from scope; it is not an exact artifact match."
        }
        EvidenceBasis::Unknown => "No artifact linkage evidence is recorded.",
        EvidenceBasis::Withheld => "Artifact linkage evidence is withheld at this boundary.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::evidence_contracts::{CaptureClass, CaptureReason};
    use agenturm_kernel::exception_candidates::{
        ExceptionCandidateId, ExceptionIdentityAnchor, ExceptionScope,
    };
    use agenturm_kernel::work_summary::SummaryValue;

    const PRIVATE_SESSION: &str = "private-session-identifier-9f2a";
    const PRIVATE_TURN: &str = "private-turn-id-77c1";
    const PRIVATE_SOURCE: &str = "fixture-source-private-4b0e";

    fn scope() -> ExceptionScope {
        ExceptionScope {
            source_id: ExtensionId::parse(PRIVATE_SOURCE).expect("valid fixture source"),
            session_id: Some(PRIVATE_SESSION.into()),
            worker_id: None,
            turn_id: Some(PRIVATE_TURN.into()),
        }
    }

    fn candidate(
        kind: ExceptionKind,
        detail: ExceptionDetail,
        coverage: ExceptionCandidateCoverage,
    ) -> ExceptionCandidate {
        ExceptionCandidate {
            id: ExceptionCandidateId {
                category: kind.category(),
                kind,
                scope: scope(),
                anchor: ExceptionIdentityAnchor::Coverage,
            },
            category: kind.category(),
            kind,
            scope: scope(),
            snapshot_id: Some(7.into()),
            observed_at_unix_ns: Some(1_798_621_200_000_000_000),
            evidence: Vec::new(),
            evidence_truncated: false,
            recorded_reason: SummaryValue::Unknown,
            coverage,
            detail,
        }
    }

    fn summary_coverage(
        state: CoverageState,
        page_truncated: bool,
        collection_truncated: bool,
        reasons: Vec<CoverageReason>,
    ) -> ExceptionCandidateCoverage {
        ExceptionCandidateCoverage::Summary {
            state,
            page_truncated,
            collection_truncated,
            reasons,
        }
    }

    fn capture_coverage(
        state: CaptureState,
        evidence_state: CoverageState,
        page_truncated: bool,
        collection_truncated: bool,
        classes_truncated: bool,
        classes: Vec<CaptureClassCoverage>,
        reasons: Vec<CaptureReason>,
    ) -> ExceptionCandidateCoverage {
        ExceptionCandidateCoverage::Capture {
            state,
            evidence_state,
            page_truncated,
            collection_truncated,
            classes_truncated,
            classes,
            reasons,
        }
    }

    fn complete_summary() -> ExceptionCandidateCoverage {
        summary_coverage(CoverageState::Complete, false, false, Vec::new())
    }

    fn all_copy_strings(copy: &DecisionCopy) -> Vec<String> {
        let mut strings = vec![
            copy.status.to_owned(),
            copy.reason.clone(),
            copy.availability.clone(),
            copy.next_step.clone(),
        ];
        for detail in &copy.details {
            strings.push(format!("{}: {}", detail.label, detail.value));
        }
        if let Some(edit) = copy.edit {
            strings.push(edit.label().to_owned());
        }
        strings
    }

    fn assert_safe_copy(copy: &DecisionCopy) {
        assert!(!copy.status.is_empty());
        assert!(!copy.reason.is_empty());
        assert!(!copy.availability.is_empty());
        assert!(!copy.next_step.is_empty());
        for text in all_copy_strings(copy) {
            let lower = text.to_ascii_lowercase();
            assert!(
                !lower.contains("ready"),
                "ambiguous ready word in copy: {text}"
            );
            assert!(
                !text.contains(PRIVATE_SESSION),
                "private session leaked: {text}"
            );
            assert!(!text.contains(PRIVATE_TURN), "private turn leaked: {text}");
            assert!(
                !text.contains(PRIVATE_SOURCE),
                "private source leaked: {text}"
            );
            assert!(!lower.contains("private-"), "private token leaked: {text}");
            assert!(!lower.contains("payload"), "private payload leaked: {text}");
            assert!(!lower.contains("https://"), "raw link leaked: {text}");
        }
    }

    #[test]
    fn golden_wait_copy_is_plain_and_explicit() {
        let wait = candidate(
            ExceptionKind::PendingRequest,
            ExceptionDetail::PendingRequest {
                reason: PendingRequestReason::Approval,
                kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
                seen: Some(true),
            },
            complete_summary(),
        );
        let copy = DecisionCopy::for_candidate(&wait);
        assert_eq!(copy.status, "Needs your response");
        assert_eq!(copy.reason, "The agent is waiting for your approval.");
        assert_eq!(
            copy.availability,
            "The request is recorded in saved evidence; no answer is recorded."
        );
        assert_eq!(
            copy.next_step,
            "Read the request in saved evidence before responding."
        );
        assert!(
            copy.details
                .iter()
                .any(|detail| { detail.label == "Request status" && detail.value == "still open" })
        );
        assert_safe_copy(&copy);

        let input = candidate(
            ExceptionKind::PendingRequest,
            ExceptionDetail::PendingRequest {
                reason: PendingRequestReason::UserInput,
                kind: None,
                seen: None,
            },
            complete_summary(),
        );
        let copy = DecisionCopy::for_candidate(&input);
        assert_eq!(copy.reason, "The agent is waiting for your input.");
        assert_safe_copy(&copy);

        // A verified live route is the only route that asks for live return.
        let mut input = DecisionInput::new(&wait);
        input.route = InboxNativeReturn::VerifiedLiveTarget;
        let copy = DecisionCopy::from_input(&input);
        assert_eq!(copy.next_step, "Return to the agent to respond.");
        assert_safe_copy(&copy);
    }

    #[test]
    fn golden_failure_copy_is_plain_and_explicit() {
        let failed = candidate(
            ExceptionKind::AgentFailed,
            ExceptionDetail::Lifecycle {
                state: agenturm_kernel::work_summary::OutcomeState::Failed,
            },
            complete_summary(),
        );
        let copy = DecisionCopy::for_candidate(&failed);
        assert_eq!(copy.status, "Failed");
        assert_eq!(copy.reason, "The run recorded a failure.");
        assert_eq!(
            copy.availability,
            "The failure is recorded in saved evidence."
        );
        assert_eq!(
            copy.next_step,
            "Inspect the failure before deciding the next step."
        );
        assert_safe_copy(&copy);

        let check = candidate(
            ExceptionKind::RecordedCheckFailed,
            ExceptionDetail::RecordedCheckFailed {
                category: Some("test".into()),
            },
            complete_summary(),
        );
        let copy = DecisionCopy::for_candidate(&check);
        assert_eq!(copy.status, "Check failed");
        assert_eq!(copy.reason, "The recorded test check failed.");
        assert_eq!(
            copy.availability,
            "A failed check is recorded in saved evidence."
        );
        assert_safe_copy(&copy);

        // A bounded category outside the allowlist is never echoed.
        let unsafe_category = candidate(
            ExceptionKind::RecordedCheckFailed,
            ExceptionDetail::RecordedCheckFailed {
                category: Some("private-check-name token=abc".into()),
            },
            complete_summary(),
        );
        let copy = DecisionCopy::for_candidate(&unsafe_category);
        assert_eq!(copy.reason, "A recorded check failed.");
        assert_safe_copy(&copy);
        assert!(
            all_copy_strings(&copy)
                .iter()
                .all(|text| !text.contains("token=abc"))
        );
    }

    #[test]
    fn golden_missing_output_copy_is_explicit() {
        let capture = candidate(
            ExceptionKind::IncompleteCaptureCoverage,
            ExceptionDetail::Collection,
            capture_coverage(
                CaptureState::MetadataOnly,
                CoverageState::Partial,
                false,
                false,
                false,
                Vec::new(),
                vec![CaptureReason::MetadataOnly],
            ),
        );
        let copy = DecisionCopy::for_candidate(&capture);
        assert_eq!(copy.status, "Output not captured");
        assert_eq!(
            copy.reason,
            "Only metadata was recorded; the raw output is missing."
        );
        assert_eq!(
            copy.availability,
            "The output is not available in saved evidence."
        );
        assert_eq!(
            copy.next_step,
            "Open capture diagnostics; capture is not retried automatically."
        );
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "Capture state" && detail.value == "metadata only")
        );
        assert_safe_copy(&copy);

        let direct =
            copy_for_capture_state(CaptureState::MetadataOnly, &[CaptureReason::MetadataOnly]);
        assert_eq!(direct.status, copy.status);
        assert_eq!(direct.reason, copy.reason);
        assert_eq!(direct.availability, copy.availability);
        assert_safe_copy(&direct);
    }

    #[test]
    fn golden_delayed_partial_data_copy_is_explicit() {
        let delayed = candidate(
            ExceptionKind::IncompleteCaptureCoverage,
            ExceptionDetail::Collection,
            capture_coverage(
                CaptureState::Partial,
                CoverageState::Partial,
                false,
                false,
                false,
                Vec::new(),
                vec![CaptureReason::CollectorDelayed],
            ),
        );
        let copy = DecisionCopy::for_candidate(&delayed);
        assert_eq!(copy.status, "Capture delayed");
        assert_eq!(
            copy.reason,
            "The collector is delayed; recorded data may be out of date."
        );
        assert_eq!(
            copy.availability,
            "Saved evidence is partial and may not include recent activity."
        );
        assert_eq!(
            copy.next_step,
            "Refresh to collect newer evidence; saved snapshots stay unchanged."
        );
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "Collector delayed" && detail.value == "yes")
        );
        assert_safe_copy(&copy);

        let partial = copy_for_capture_state(CaptureState::Partial, &[]);
        assert_eq!(partial.status, "Evidence partial");
        assert_eq!(
            partial.reason,
            "Only part of the recorded evidence is available."
        );
        assert_eq!(partial.availability, "The saved evidence is partial.");
        assert_safe_copy(&partial);
    }

    #[test]
    fn golden_truncated_history_copy_is_explicit() {
        let summary = candidate(
            ExceptionKind::IncompleteSummaryCoverage,
            ExceptionDetail::Collection,
            summary_coverage(
                CoverageState::Partial,
                true,
                false,
                vec![CoverageReason::EarlierObservationsOmitted],
            ),
        );
        let copy = DecisionCopy::for_candidate(&summary);
        assert_eq!(copy.status, "History truncated");
        assert_eq!(
            copy.reason,
            "Older observations were omitted by the page limit."
        );
        assert_eq!(
            copy.availability,
            "Only the retained page is available; earlier history is missing."
        );
        assert_eq!(
            copy.next_step,
            "Review the available records; omitted history cannot be inferred."
        );
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "History truncated" && detail.value == "page limit")
        );
        assert_safe_copy(&copy);

        let capture = candidate(
            ExceptionKind::IncompleteCaptureCoverage,
            ExceptionDetail::Collection,
            capture_coverage(
                CaptureState::Partial,
                CoverageState::Partial,
                false,
                false,
                false,
                Vec::new(),
                vec![CaptureReason::PageLimited],
            ),
        );
        let copy = DecisionCopy::for_candidate(&capture);
        assert_eq!(copy.status, "History truncated");
        assert_eq!(copy.reason, "Older history was omitted by a capture limit.");
        assert_eq!(
            copy.availability,
            "Only the retained history is available; earlier records are missing."
        );
        assert_safe_copy(&copy);

        // Explicit history truncation on another run adds availability without
        // replacing its primary reason.
        let failed = candidate(
            ExceptionKind::AgentFailed,
            ExceptionDetail::Lifecycle {
                state: agenturm_kernel::work_summary::OutcomeState::Failed,
            },
            complete_summary(),
        );
        let input = DecisionInput::new(&failed).with_truncated_history(true);
        let copy = DecisionCopy::from_input(&input);
        assert_eq!(copy.reason, "The run recorded a failure.");
        assert!(
            copy.availability
                .contains("Some history was omitted by a bound.")
        );
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "History truncated" && detail.value == "yes")
        );
        assert_safe_copy(&copy);
    }

    #[test]
    fn golden_reported_edit_after_pass_keeps_provenance() {
        let completed = candidate(
            ExceptionKind::AgentCompletedWithStaleCheck,
            ExceptionDetail::Completed {
                verification: VerificationStatus::Stale,
                checks_truncated: false,
            },
            complete_summary(),
        );
        let input = DecisionInput::new(&completed)
            .with_revision(RevisionVerdict::PassedBeforeLaterChange)
            .with_check_result(CheckResult::Passed)
            .with_evidence_basis(EvidenceBasis::Recorded)
            .with_change_evidence(ChangeEvidence::ReportedEdit);
        let copy = DecisionCopy::from_input(&input);
        assert_eq!(copy.status, "Review needed");
        assert_eq!(
            copy.reason,
            "A recorded check passed before a later reported edit."
        );
        assert_eq!(
            copy.availability,
            "The check predates a later reported edit; timing alone does not confirm which revision was checked, and the later edit is reported, not a confirmed write."
        );
        assert_eq!(
            copy.next_step,
            "Review the earlier check and the later change before accepting the work."
        );
        assert_eq!(copy.edit, Some(EditProvenance::ReportedEdit));
        let edit = copy.edit.expect("reported edit provenance");
        assert!(edit.is_reported_edit());
        assert!(!edit.is_confirmed_write());
        assert_eq!(edit.label(), "Reported edit · not a confirmed write");
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "Edit provenance"
                    && detail.value == "Reported edit · not a confirmed write")
        );
        assert!(copy.details.iter().any(|detail| {
            detail.label == "Revision verdict" && detail.value == "passed before later change"
        }));
        assert_safe_copy(&copy);

        // A later confirmed write is never folded into reported-edit wording.
        let confirmed = DecisionInput::new(&completed)
            .with_revision(RevisionVerdict::PassedBeforeLaterChange)
            .with_change_evidence(ChangeEvidence::VerifiedMutation);
        let copy = DecisionCopy::from_input(&confirmed);
        assert_eq!(
            copy.reason,
            "A recorded check passed before a later confirmed write."
        );
        assert_eq!(copy.edit, Some(EditProvenance::ConfirmedWrite));
        assert!(!copy.availability.contains("not a confirmed write"));
        assert_safe_copy(&copy);

        // Unknown provenance stays cautious and never upgrades to a write.
        let unknown =
            DecisionInput::new(&completed).with_revision(RevisionVerdict::PassedBeforeLaterChange);
        let copy = DecisionCopy::from_input(&unknown);
        assert_eq!(
            copy.reason,
            "A recorded check passed before a later change."
        );
        assert_eq!(copy.edit, None);
        assert_safe_copy(&copy);
    }

    #[test]
    fn change_evidence_separates_reported_edits_from_confirmed_writes() {
        assert_eq!(
            EditProvenance::from_evidence(ChangeEvidence::ReportedEdit),
            EditProvenance::ReportedEdit
        );
        assert_eq!(
            EditProvenance::from_evidence(ChangeEvidence::ReportedTarget),
            EditProvenance::ReportedTarget
        );
        assert_eq!(
            EditProvenance::from_evidence(ChangeEvidence::AttemptedFileOperation),
            EditProvenance::AttemptedFileOperation
        );
        assert_eq!(
            EditProvenance::from_evidence(ChangeEvidence::VerifiedMutation),
            EditProvenance::ConfirmedWrite
        );
        assert_eq!(
            EditProvenance::from_evidence(ChangeEvidence::Unknown),
            EditProvenance::Unknown
        );
        for evidence in [
            ChangeEvidence::ReportedEdit,
            ChangeEvidence::ReportedTarget,
            ChangeEvidence::AttemptedFileOperation,
            ChangeEvidence::Unknown,
        ] {
            let provenance = EditProvenance::from_evidence(evidence);
            assert!(!provenance.is_confirmed_write());
            assert!(provenance.label().contains("not"));
            assert!(provenance.label().contains("confirmed write"));
        }
        let confirmed = EditProvenance::from_evidence(ChangeEvidence::VerifiedMutation);
        assert!(confirmed.is_confirmed_write());
        assert!(confirmed.label().starts_with("Confirmed write"));
        assert!(!confirmed.label().contains("not a confirmed write"));
    }

    #[test]
    fn revision_and_check_results_stay_cautious() {
        let completed = candidate(
            ExceptionKind::AgentCompleted,
            ExceptionDetail::Completed {
                verification: VerificationStatus::Passed,
                checks_truncated: false,
            },
            complete_summary(),
        );
        for verdict in [
            RevisionVerdict::PassedForRecordedRevision,
            RevisionVerdict::PassedBeforeLaterChange,
            RevisionVerdict::FailedForRecordedRevision,
            RevisionVerdict::NoApplicableCheckRecorded,
            RevisionVerdict::RevisionOrCoverageUnknown,
        ] {
            let copy =
                DecisionCopy::from_input(&DecisionInput::new(&completed).with_revision(verdict));
            assert!(
                copy.details.iter().any(|detail| {
                    detail.label == "Revision verdict"
                        && detail.value == revision_verdict_label(verdict)
                }),
                "missing verdict detail for {verdict:?}"
            );
            if verdict == RevisionVerdict::PassedForRecordedRevision {
                assert!(copy.reason.contains("recorded"));
                assert!(
                    copy.availability
                        .contains("does not verify the current work files")
                );
                assert!(!copy.reason.to_ascii_lowercase().contains("all tests"));
            }
            if verdict == RevisionVerdict::RevisionOrCoverageUnknown {
                assert!(copy.availability.contains("do not treat it as passed"));
            }
            assert_safe_copy(&copy);
        }

        for result in [
            CheckResult::Passed,
            CheckResult::Failed,
            CheckResult::Unknown,
        ] {
            let copy =
                DecisionCopy::from_input(&DecisionInput::new(&completed).with_check_result(result));
            assert!(copy.details.iter().any(|detail| {
                detail.label == "Check result" && detail.value == check_result_label(result)
            }));
            if result == CheckResult::Passed {
                assert!(
                    copy.availability
                        .contains("does not verify the current work files")
                );
                assert!(!copy.status.eq_ignore_ascii_case("ready"));
            }
            assert_safe_copy(&copy);
        }
    }

    #[test]
    fn evidence_basis_is_explicit_and_never_promoted() {
        let completed = candidate(
            ExceptionKind::AgentCompleted,
            ExceptionDetail::Completed {
                verification: VerificationStatus::Passed,
                checks_truncated: false,
            },
            complete_summary(),
        );
        for basis in [
            EvidenceBasis::Recorded,
            EvidenceBasis::InferredFromScope,
            EvidenceBasis::Unknown,
            EvidenceBasis::Withheld,
        ] {
            let copy = DecisionCopy::from_input(
                &DecisionInput::new(&completed).with_evidence_basis(basis),
            );
            assert!(copy.details.iter().any(|detail| {
                detail.label == "Evidence basis" && detail.value == basis_label(basis)
            }));
            if basis == EvidenceBasis::InferredFromScope {
                assert!(copy.availability.contains("not an exact artifact match"));
                assert!(copy.availability.contains("inferred from scope"));
            }
            if basis == EvidenceBasis::Withheld {
                assert!(copy.availability.contains("withheld at this boundary"));
            }
            if basis == EvidenceBasis::Unknown {
                assert!(
                    copy.availability
                        .contains("No artifact linkage evidence is recorded.")
                );
            }
            assert_safe_copy(&copy);
        }
    }

    #[test]
    fn availability_and_presentation_are_explicit_and_never_ready() {
        for availability in [
            InboxAvailability::Ready,
            InboxAvailability::Loading,
            InboxAvailability::Unauthorized {
                reason: InboxUnauthorizedReason::PermissionDenied,
            },
            InboxAvailability::Unauthorized {
                reason: InboxUnauthorizedReason::SourceUnavailable,
            },
            InboxAvailability::Unauthorized {
                reason: InboxUnauthorizedReason::Withheld,
            },
        ] {
            let copy = DecisionCopy::for_availability(&availability);
            assert_safe_copy(&copy);
            assert!(!copy.status.eq_ignore_ascii_case("ready"));
            assert!(!copy.availability.is_empty());
            assert!(!copy.next_step.is_empty());
        }
        let available = DecisionCopy::for_availability(&InboxAvailability::Ready);
        assert_eq!(available.status, "Review available");
        assert_eq!(
            available.availability,
            "Saved evidence is available in this view."
        );
        let denied = DecisionCopy::for_availability(&InboxAvailability::Unauthorized {
            reason: InboxUnauthorizedReason::PermissionDenied,
        });
        assert!(denied.next_step.contains("existing grant controls"));
        assert!(denied.next_step.contains("does not widen access"));

        for presentation in [
            InboxPresentation::Ready,
            InboxPresentation::Loading,
            InboxPresentation::Empty,
            InboxPresentation::FilterEmpty,
            InboxPresentation::Partial,
            InboxPresentation::Unauthorized {
                reason: InboxUnauthorizedReason::PermissionDenied,
            },
            InboxPresentation::Unauthorized {
                reason: InboxUnauthorizedReason::SourceUnavailable,
            },
            InboxPresentation::Unauthorized {
                reason: InboxUnauthorizedReason::Withheld,
            },
        ] {
            let copy = DecisionCopy::for_presentation(presentation);
            assert_safe_copy(&copy);
            assert!(!copy.status.eq_ignore_ascii_case("ready"));
            assert!(!copy.reason.is_empty());
            assert!(!copy.availability.is_empty());
            assert!(!copy.next_step.is_empty());
        }
    }

    #[test]
    fn capture_state_mapping_is_exhaustive_and_safe() {
        let cases = [
            (CaptureState::Captured, "Evidence captured"),
            (CaptureState::Partial, "Evidence partial"),
            (CaptureState::MetadataOnly, "Output not captured"),
            (CaptureState::Unsupported, "Capture not supported"),
            (CaptureState::Unavailable, "Capture unavailable"),
            (CaptureState::Unknown, "Capture status unknown"),
        ];
        for (state, expected) in cases {
            let copy = copy_for_capture_state(state, &[]);
            assert_eq!(copy.status, expected);
            assert_safe_copy(&copy);
        }
        let capture = candidate(
            ExceptionKind::IncompleteCaptureCoverage,
            ExceptionDetail::Collection,
            capture_coverage(
                CaptureState::Partial,
                CoverageState::Partial,
                false,
                false,
                true,
                vec![CaptureClassCoverage {
                    class: CaptureClass::Checks,
                    state: CaptureState::Partial,
                    observed: SummaryValue::Known(1),
                    expected: SummaryValue::Known(2),
                    reasons: vec![CaptureReason::PermissionDenied],
                }],
                vec![CaptureReason::MetadataOnly],
            ),
        );
        let copy = DecisionCopy::for_candidate(&capture);
        assert_eq!(copy.status, "Capture permission denied");
        assert!(copy.availability.contains("no new grant is created here"));
        assert_safe_copy(&copy);
        assert!(
            copy.details
                .iter()
                .any(|detail| detail.label == "Capture classes truncated" && detail.value == "yes")
        );
    }

    #[test]
    fn expanded_details_stay_separate_from_default_copy() {
        let completed = candidate(
            ExceptionKind::AgentCompleted,
            ExceptionDetail::Completed {
                verification: VerificationStatus::Passed,
                checks_truncated: false,
            },
            complete_summary(),
        );
        let input = DecisionInput::new(&completed)
            .with_revision(RevisionVerdict::PassedForRecordedRevision)
            .with_check_result(CheckResult::Passed)
            .with_evidence_basis(EvidenceBasis::Recorded);
        let copy = DecisionCopy::from_input(&input);
        let default_text = format!(
            "{} {} {} {}",
            copy.status, copy.reason, copy.availability, copy.next_step
        );
        assert!(!default_text.contains("Revision verdict:"));
        assert!(!default_text.contains("Evidence basis:"));
        let expanded = copy.expanded_lines().join("\n");
        assert!(expanded.contains("Revision verdict: passed for recorded revision"));
        assert!(expanded.contains("Check result: passed"));
        assert!(expanded.contains("Evidence basis: recorded"));
    }
}
