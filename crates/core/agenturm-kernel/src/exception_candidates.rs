//! Pure provider-neutral exception candidate reducer for evidence-backed review.
//!
//! This module reduces already admitted [`WorkSummary`] records and explicit
//! [`CaptureCoverage`] projections into a bounded, sorted set of typed
//! exception candidates. It is intentionally independent from provider parsers,
//! storage, application adapters and UI shell code.
//!
//! Candidates keep four categories separate:
//! - [`ExceptionCategory::Working`]: an exact recorded running lifecycle;
//! - [`ExceptionCategory::NeedsResponse`]: an exact recorded pending request;
//! - [`ExceptionCategory::ReadyForReview`]: recorded completion, terminal
//!   failure or interruption, and recorded tool/check failures;
//! - [`ExceptionCategory::CollectionAttention`]: explicit incomplete summary or
//!   capture coverage.
//!
//! Ordering preserves the existing running-agent priority (working agents sort
//! first) until UX qualification. Within a category, only recorded fact time
//! and exact identity break ties. Requests, review items and collection health
//! are never collapsed into one severity number.
//!
//! Every candidate identity is anchored to exact source, session, optional
//! worker/turn and the primary admitted event/revision (or an explicit coverage
//! anchor when coverage has no fact). Task titles and session strings alone are
//! never identities. A candidate records only closed metadata and bounded
//! [`ExceptionEvidenceRef`] references: no prompt, command, path, payload,
//! title, action label or raw error cause crosses this boundary.
//!
//! Semantics that stay explicit:
//! - a recorded check pass or completion is retained evidence, never proof of
//!   the current worktree or independent verification;
//! - a missing or unsafe recorded reason stays `Unknown` or `Withheld` and is
//!   never replaced by an inferred cause;
//! - incomplete capture stays separate from agent failure, and unsupported
//!   capture classes keep their state instead of becoming zero counts;
//! - duplicate start/finish and companion tool/check records collapse only on
//!   exact operation identity (source/session/worker/turn/operation), never
//!   across sibling workers or different check categories.

use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use crate::evidence_contracts::{
    CaptureClassCoverage, CaptureCoverage, CaptureReason, CaptureState, EvidenceReferenceKind,
    EvidenceReferenceRole, ExceptionEvidenceRef, MAX_CAPTURE_CLASSES, MAX_CAPTURE_REASONS,
};
use crate::native_review::NativeRequestKind;
use crate::work_summary::{
    ActionResult, CheckFact, CheckResult, CoverageReason, CoverageState, EvidenceCoverage, FactRef,
    OutcomeState, PendingRequestReason, SummaryValue, VerificationStatus, WorkActionKind,
    WorkSummary,
};
use crate::{ExtensionId, ReadSnapshot};

/// Maximum number of exception candidates returned in one bounded reduction.
pub const MAX_EXCEPTION_CANDIDATES: usize = 64;
/// Maximum number of evidence references retained for one candidate.
pub const MAX_EXCEPTION_EVIDENCE_REFS: usize = 8;
/// Maximum length of a bounded recorded reason token.
pub const MAX_EXCEPTION_REASON_CODE_BYTES: usize = 128;

/// Separate exception categories. Categories are not one collapsed severity.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExceptionCategory {
    /// Exact pending human request requiring response or inspection.
    NeedsResponse,
    /// Exact recorded running lifecycle.
    Working,
    /// Recorded completion, terminal failure/interruption or recorded failure.
    ReadyForReview,
    /// Explicit incomplete summary or capture coverage.
    CollectionAttention,
}

/// Closed kind of exception candidate. A recorded failure is never the same
/// kind as a terminal run failure.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExceptionKind {
    PendingRequest,
    AgentRunning,
    AgentCompleted,
    AgentCompletedWithStaleCheck,
    AgentFailed,
    AgentInterrupted,
    RecordedCheckFailed,
    RecordedToolFailed,
    IncompleteSummaryCoverage,
    IncompleteCaptureCoverage,
}

impl ExceptionKind {
    pub fn category(self) -> ExceptionCategory {
        match self {
            Self::PendingRequest => ExceptionCategory::NeedsResponse,
            Self::AgentRunning => ExceptionCategory::Working,
            Self::AgentCompleted
            | Self::AgentCompletedWithStaleCheck
            | Self::AgentFailed
            | Self::AgentInterrupted
            | Self::RecordedCheckFailed
            | Self::RecordedToolFailed => ExceptionCategory::ReadyForReview,
            Self::IncompleteSummaryCoverage | Self::IncompleteCaptureCoverage => {
                ExceptionCategory::CollectionAttention
            }
        }
    }
}

/// Exact scope for one candidate. Missing optional identities stay `None` and
/// never match a named worker or turn. Session is absent only for source-scope
/// capture coverage.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ExceptionScope {
    pub source_id: ExtensionId,
    pub session_id: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

/// Stable anchor for a candidate identity. Fact candidates use exact event and
/// revision; coverage candidates use an explicit coverage anchor.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExceptionIdentityAnchor {
    Fact { event_id: String, revision: u32 },
    Coverage,
}

/// Stable selection identity built from exact scope, category, kind and the
/// primary fact event/revision (or explicit coverage anchor). Task title and
/// session string alone are never identities.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ExceptionCandidateId {
    pub category: ExceptionCategory,
    pub kind: ExceptionKind,
    pub scope: ExceptionScope,
    pub anchor: ExceptionIdentityAnchor,
}

/// Bounded recorded reason token. Invalid or oversized raw text is withheld by
/// the reducer instead of being exposed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExceptionReasonCode(String);

impl ExceptionReasonCode {
    pub fn parse(value: &str) -> Option<Self> {
        (!value.is_empty()
            && value.len() <= MAX_EXCEPTION_REASON_CODE_BYTES
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            }))
        .then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ExceptionReasonCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Coverage carried by one candidate so partial evidence never reads as a
/// complete observation. Summary and capture coverage stay distinguishable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExceptionCandidateCoverage {
    Summary {
        state: CoverageState,
        page_truncated: bool,
        collection_truncated: bool,
        reasons: Vec<CoverageReason>,
    },
    Capture {
        state: CaptureState,
        evidence_state: CoverageState,
        page_truncated: bool,
        collection_truncated: bool,
        classes_truncated: bool,
        classes: Vec<CaptureClassCoverage>,
        reasons: Vec<CaptureReason>,
    },
}

/// Closed, metadata-only candidate details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExceptionDetail {
    PendingRequest {
        reason: PendingRequestReason,
        kind: Option<NativeRequestKind>,
        seen: Option<bool>,
    },
    Lifecycle {
        state: OutcomeState,
    },
    Completed {
        verification: VerificationStatus,
        checks_truncated: bool,
    },
    RecordedCheckFailed {
        /// Safe bounded check category; unrecognized categories become `other`.
        category: Option<String>,
    },
    RecordedToolFailed {
        action_kind: WorkActionKind,
        result: ActionResult,
    },
    Collection,
}

/// One precise exception candidate. Evidence references are bounded and refer
/// only to exact admitted facts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExceptionCandidate {
    pub id: ExceptionCandidateId,
    pub category: ExceptionCategory,
    pub kind: ExceptionKind,
    pub scope: ExceptionScope,
    pub snapshot_id: Option<ReadSnapshot>,
    pub observed_at_unix_ns: Option<u64>,
    pub evidence: Vec<ExceptionEvidenceRef>,
    pub evidence_truncated: bool,
    pub recorded_reason: SummaryValue<ExceptionReasonCode>,
    pub coverage: ExceptionCandidateCoverage,
    pub detail: ExceptionDetail,
}

/// Closed reasons why a reduction is partial or exhausted.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExceptionCoverageReason {
    InputPageTruncated,
    SummaryCoverageIncomplete,
    CaptureCoverageIncomplete,
    CandidateLimitReached,
    EvidenceLimitReached,
    InvalidInputIgnored,
}

/// Explicit coverage of the reduction itself: what was examined, what was
/// incomplete on input, and whether results were bounded or truncated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExceptionSelectionCoverage {
    pub summaries_examined: usize,
    pub capture_scopes_examined: usize,
    pub invalid_inputs_ignored: usize,
    pub summary_coverage_incomplete: usize,
    pub capture_coverage_incomplete: usize,
    pub candidates_considered: usize,
    pub candidates_retained: usize,
    pub page_truncated: bool,
    pub candidates_truncated: bool,
    pub evidence_truncated: bool,
    pub reasons: Vec<ExceptionCoverageReason>,
}

impl ExceptionSelectionCoverage {
    /// Complete only when inputs were complete, valid and not bounded away.
    pub fn is_complete(&self) -> bool {
        !self.page_truncated
            && !self.candidates_truncated
            && !self.evidence_truncated
            && self.invalid_inputs_ignored == 0
            && self.summary_coverage_incomplete == 0
            && self.capture_coverage_incomplete == 0
    }

    pub fn is_partial(&self) -> bool {
        !self.is_complete()
    }

    /// True when more candidates existed than the bounded result retained.
    pub fn is_exhausted(&self) -> bool {
        self.candidates_truncated
    }
}

/// Bounded reduction result: candidates plus explicit selection coverage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExceptionReduction {
    pub candidates: Vec<ExceptionCandidate>,
    pub coverage: ExceptionSelectionCoverage,
}

impl ExceptionReduction {
    pub fn in_category(
        &self,
        category: ExceptionCategory,
    ) -> impl Iterator<Item = &ExceptionCandidate> {
        self.candidates
            .iter()
            .filter(move |candidate| candidate.category == category)
    }

    pub fn candidate(&self, id: &ExceptionCandidateId) -> Option<&ExceptionCandidate> {
        self.candidates.iter().find(|candidate| &candidate.id == id)
    }
}

/// Reduce admitted work summaries and explicit capture coverage into bounded,
/// typed exception candidates. `page_truncated` means the caller's input page
/// omitted older records.
pub fn reduce_exception_candidates(
    summaries: &[WorkSummary],
    capture: &[CaptureCoverage],
    page_truncated: bool,
) -> ExceptionReduction {
    let mut builder = ReductionBuilder::new(summaries.len(), capture.len(), page_truncated);
    for summary in summaries {
        builder.add_summary(summary);
    }
    for coverage in capture {
        builder.add_capture(coverage);
    }
    builder.finish()
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FactIdentity {
    source_id: ExtensionId,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    event_id: String,
    revision: u32,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct OperationIdentity {
    source_id: ExtensionId,
    session_id: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: String,
}

#[derive(Clone)]
struct CheckFailureRecord {
    fact: FactRef,
    raw_category: Option<String>,
    operation: Option<OperationIdentity>,
    coverage: ExceptionCandidateCoverage,
    scope_snapshot: Option<ReadSnapshot>,
}

#[derive(Clone)]
struct ToolFailureRecord {
    fact: FactRef,
    action_kind: WorkActionKind,
    result: ActionResult,
    operation: Option<OperationIdentity>,
    coverage: ExceptionCandidateCoverage,
    scope_snapshot: Option<ReadSnapshot>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum FailureGroupKey {
    Operation {
        operation: OperationIdentity,
        check_category: Option<String>,
    },
    Fact {
        fact: FactIdentity,
        check_category: Option<String>,
    },
}

#[derive(Default)]
struct EvidenceCollector {
    refs: Vec<ExceptionEvidenceRef>,
    truncated: bool,
}

impl EvidenceCollector {
    fn push(&mut self, kind: EvidenceReferenceKind, fact: &FactRef, role: EvidenceReferenceRole) {
        let reference = ExceptionEvidenceRef {
            kind,
            fact: fact.clone(),
            role,
        };
        if self.refs.iter().any(|existing| {
            existing.kind == reference.kind
                && existing.fact == reference.fact
                && existing.role == reference.role
        }) {
            return;
        }
        if self.refs.len() >= MAX_EXCEPTION_EVIDENCE_REFS {
            self.truncated = true;
            return;
        }
        self.refs.push(reference);
    }

    fn finish(self) -> (Vec<ExceptionEvidenceRef>, bool) {
        (self.refs, self.truncated)
    }
}

struct ReductionBuilder {
    summaries_examined: usize,
    capture_scopes_examined: usize,
    invalid_inputs_ignored: usize,
    summary_coverage_incomplete: usize,
    capture_coverage_incomplete: usize,
    page_truncated: bool,
    candidates: BTreeMap<ExceptionCandidateId, ExceptionCandidate>,
    check_failures: BTreeMap<FactIdentity, CheckFailureRecord>,
    tool_failures: BTreeMap<FactIdentity, ToolFailureRecord>,
    starts: BTreeMap<OperationIdentity, Vec<FactRef>>,
}

impl ReductionBuilder {
    fn new(summaries: usize, capture: usize, page_truncated: bool) -> Self {
        Self {
            summaries_examined: summaries,
            capture_scopes_examined: capture,
            invalid_inputs_ignored: 0,
            summary_coverage_incomplete: 0,
            capture_coverage_incomplete: 0,
            page_truncated,
            candidates: BTreeMap::new(),
            check_failures: BTreeMap::new(),
            tool_failures: BTreeMap::new(),
            starts: BTreeMap::new(),
        }
    }

    fn validate_summary_fact(&mut self, fact: &FactRef, summary: &WorkSummary) -> bool {
        if summary_fact_in_scope(fact, summary) && scope_from_fact(fact).is_some() {
            true
        } else {
            self.invalid_inputs_ignored += 1;
            false
        }
    }

    fn add_summary(&mut self, summary: &WorkSummary) {
        let Some(summary_scope) = summary_scope(summary) else {
            self.invalid_inputs_ignored += 1;
            return;
        };
        self.page_truncated |= summary.evidence_coverage.page_truncated;
        let section_truncated = summary
            .verification
            .known()
            .is_some_and(|verification| verification.checks_truncated)
            || summary
                .reported_changes
                .known()
                .is_some_and(|changes| changes.records_truncated);
        let summary_coverage =
            summary_candidate_coverage(&summary.evidence_coverage, section_truncated);
        if summary_coverage_incomplete(&summary.evidence_coverage) || section_truncated {
            self.summary_coverage_incomplete += 1;
            let id = ExceptionCandidateId {
                category: ExceptionCategory::CollectionAttention,
                kind: ExceptionKind::IncompleteSummaryCoverage,
                scope: summary_scope.clone(),
                anchor: ExceptionIdentityAnchor::Coverage,
            };
            insert_candidate(
                &mut self.candidates,
                ExceptionCandidate {
                    id,
                    category: ExceptionCategory::CollectionAttention,
                    kind: ExceptionKind::IncompleteSummaryCoverage,
                    scope: summary_scope,
                    snapshot_id: summary
                        .evidence_coverage
                        .snapshot_id
                        .or(summary.scope.snapshot_id),
                    observed_at_unix_ns: None,
                    evidence: Vec::new(),
                    evidence_truncated: false,
                    recorded_reason: SummaryValue::Unknown,
                    coverage: summary_coverage.clone(),
                    detail: ExceptionDetail::Collection,
                },
            );
        }

        let scope_snapshot = summary.scope.snapshot_id;
        let verification = summary.verification.known();
        let checks_truncated =
            verification.is_some_and(|verification| verification.checks_truncated);
        let mut latest_checks: BTreeMap<String, CheckFact> = BTreeMap::new();
        if let Some(verification) = verification {
            for check in &verification.checks {
                if self.validate_summary_fact(&check.fact, summary) {
                    latest_checks.insert(check.category.clone(), check.clone());
                }
            }
        }
        let valid_change_facts: Vec<FactRef> =
            if let Some(changes) = summary.reported_changes.known() {
                changes
                    .records
                    .iter()
                    .filter(|change| self.validate_summary_fact(&change.fact, summary))
                    .map(|change| change.fact.clone())
                    .collect()
            } else {
                Vec::new()
            };

        if let SummaryValue::Known(pending) | SummaryValue::Partial(pending) =
            &summary.pending_request
            && self.validate_summary_fact(&pending.fact, summary)
            && let Some(scope) = scope_from_fact(&pending.fact)
        {
            let mut evidence = EvidenceCollector::default();
            evidence.push(
                EvidenceReferenceKind::Request,
                &pending.fact,
                EvidenceReferenceRole::Primary,
            );
            let (evidence_refs, evidence_truncated) = evidence.finish();
            let id = ExceptionCandidateId {
                category: ExceptionCategory::NeedsResponse,
                kind: ExceptionKind::PendingRequest,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: pending.fact.event_id.clone(),
                    revision: pending.fact.revision,
                },
            };
            insert_candidate(
                &mut self.candidates,
                ExceptionCandidate {
                    id,
                    category: ExceptionCategory::NeedsResponse,
                    kind: ExceptionKind::PendingRequest,
                    scope,
                    snapshot_id: pending.fact.snapshot_id.or(scope_snapshot),
                    observed_at_unix_ns: fact_recorded_time(&pending.fact),
                    evidence: evidence_refs,
                    evidence_truncated,
                    recorded_reason: SummaryValue::Unknown,
                    coverage: summary_coverage.clone(),
                    detail: ExceptionDetail::PendingRequest {
                        reason: pending.reason,
                        kind: pending.kind,
                        seen: pending.seen,
                    },
                },
            );
        }

        let outcome_present = matches!(
            &summary.outcome,
            SummaryValue::Known(_) | SummaryValue::Partial(_)
        );
        if let SummaryValue::Known(outcome) | SummaryValue::Partial(outcome) = &summary.outcome
            && self.validate_summary_fact(&outcome.fact, summary)
            && let Some(scope) = scope_from_fact(&outcome.fact)
        {
            match outcome.state {
                OutcomeState::Running => {
                    let mut evidence = EvidenceCollector::default();
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &outcome.fact,
                        EvidenceReferenceRole::Primary,
                    );
                    let (evidence_refs, evidence_truncated) = evidence.finish();
                    let id = ExceptionCandidateId {
                        category: ExceptionCategory::Working,
                        kind: ExceptionKind::AgentRunning,
                        scope: scope.clone(),
                        anchor: ExceptionIdentityAnchor::Fact {
                            event_id: outcome.fact.event_id.clone(),
                            revision: outcome.fact.revision,
                        },
                    };
                    insert_candidate(
                        &mut self.candidates,
                        ExceptionCandidate {
                            id,
                            category: ExceptionCategory::Working,
                            kind: ExceptionKind::AgentRunning,
                            scope,
                            snapshot_id: outcome.fact.snapshot_id.or(scope_snapshot),
                            observed_at_unix_ns: fact_recorded_time(&outcome.fact),
                            evidence: evidence_refs,
                            evidence_truncated,
                            recorded_reason: SummaryValue::Unknown,
                            coverage: summary_coverage.clone(),
                            detail: ExceptionDetail::Lifecycle {
                                state: OutcomeState::Running,
                            },
                        },
                    );
                }
                OutcomeState::Completed => {
                    let status = summary
                        .verification
                        .known()
                        .map_or(VerificationStatus::Unknown, |verification| {
                            verification.status
                        });
                    let stale = status == VerificationStatus::Stale;
                    let kind = if stale {
                        ExceptionKind::AgentCompletedWithStaleCheck
                    } else {
                        ExceptionKind::AgentCompleted
                    };
                    let mut evidence = EvidenceCollector::default();
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &outcome.fact,
                        EvidenceReferenceRole::Primary,
                    );
                    if stale {
                        for check in latest_checks.values() {
                            evidence.push(
                                EvidenceReferenceKind::Check,
                                &check.fact,
                                EvidenceReferenceRole::Supporting,
                            );
                        }
                        for change in &valid_change_facts {
                            evidence.push(
                                EvidenceReferenceKind::Change,
                                change,
                                EvidenceReferenceRole::Context,
                            );
                        }
                    }
                    let (evidence_refs, evidence_truncated) = evidence.finish();
                    let id = ExceptionCandidateId {
                        category: ExceptionCategory::ReadyForReview,
                        kind,
                        scope: scope.clone(),
                        anchor: ExceptionIdentityAnchor::Fact {
                            event_id: outcome.fact.event_id.clone(),
                            revision: outcome.fact.revision,
                        },
                    };
                    insert_candidate(
                        &mut self.candidates,
                        ExceptionCandidate {
                            id,
                            category: ExceptionCategory::ReadyForReview,
                            kind,
                            scope,
                            snapshot_id: outcome.fact.snapshot_id.or(scope_snapshot),
                            observed_at_unix_ns: fact_recorded_time(&outcome.fact),
                            evidence: evidence_refs,
                            evidence_truncated,
                            recorded_reason: SummaryValue::Unknown,
                            coverage: summary_coverage.clone(),
                            detail: ExceptionDetail::Completed {
                                verification: status,
                                checks_truncated,
                            },
                        },
                    );
                }
                OutcomeState::Failed | OutcomeState::Interrupted => {
                    let (kind, state) = if outcome.state == OutcomeState::Failed {
                        (ExceptionKind::AgentFailed, OutcomeState::Failed)
                    } else {
                        (ExceptionKind::AgentInterrupted, OutcomeState::Interrupted)
                    };
                    let mut evidence = EvidenceCollector::default();
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &outcome.fact,
                        EvidenceReferenceRole::Primary,
                    );
                    let (evidence_refs, evidence_truncated) = evidence.finish();
                    let id = ExceptionCandidateId {
                        category: ExceptionCategory::ReadyForReview,
                        kind,
                        scope: scope.clone(),
                        anchor: ExceptionIdentityAnchor::Fact {
                            event_id: outcome.fact.event_id.clone(),
                            revision: outcome.fact.revision,
                        },
                    };
                    insert_candidate(
                        &mut self.candidates,
                        ExceptionCandidate {
                            id,
                            category: ExceptionCategory::ReadyForReview,
                            kind,
                            scope,
                            snapshot_id: outcome.fact.snapshot_id.or(scope_snapshot),
                            observed_at_unix_ns: fact_recorded_time(&outcome.fact),
                            evidence: evidence_refs,
                            evidence_truncated,
                            recorded_reason: recorded_reason(outcome.reason_code.as_deref()),
                            coverage: summary_coverage.clone(),
                            detail: ExceptionDetail::Lifecycle { state },
                        },
                    );
                }
                OutcomeState::Paused | OutcomeState::Unknown => {}
            }
        }

        for check in latest_checks.values() {
            if check.result != CheckResult::Failed {
                continue;
            }
            self.add_check_failure(CheckFailureRecord {
                fact: check.fact.clone(),
                raw_category: Some(check.category.clone()),
                operation: operation_identity(&check.fact),
                coverage: summary_coverage.clone(),
                scope_snapshot,
            });
        }

        if let SummaryValue::Known(action) | SummaryValue::Partial(action) = &summary.latest_action
            && self.validate_summary_fact(&action.fact, summary)
        {
            let operation = operation_identity(&action.fact);
            if action.result == ActionResult::Started {
                if !outcome_present
                    && action.kind == WorkActionKind::Lifecycle
                    && let Some(scope) = scope_from_fact(&action.fact)
                {
                    let mut evidence = EvidenceCollector::default();
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &action.fact,
                        EvidenceReferenceRole::Primary,
                    );
                    let (evidence_refs, evidence_truncated) = evidence.finish();
                    let id = ExceptionCandidateId {
                        category: ExceptionCategory::Working,
                        kind: ExceptionKind::AgentRunning,
                        scope: scope.clone(),
                        anchor: ExceptionIdentityAnchor::Fact {
                            event_id: action.fact.event_id.clone(),
                            revision: action.fact.revision,
                        },
                    };
                    insert_candidate(
                        &mut self.candidates,
                        ExceptionCandidate {
                            id,
                            category: ExceptionCategory::Working,
                            kind: ExceptionKind::AgentRunning,
                            scope,
                            snapshot_id: action.fact.snapshot_id.or(scope_snapshot),
                            observed_at_unix_ns: fact_recorded_time(&action.fact),
                            evidence: evidence_refs,
                            evidence_truncated,
                            recorded_reason: SummaryValue::Unknown,
                            coverage: summary_coverage.clone(),
                            detail: ExceptionDetail::Lifecycle {
                                state: OutcomeState::Running,
                            },
                        },
                    );
                }
                if let Some(operation) = operation {
                    self.starts
                        .entry(operation)
                        .or_default()
                        .push(action.fact.clone());
                }
            } else if action.result.is_failure() {
                match action.kind {
                    WorkActionKind::Lifecycle => {
                        // Terminal run failure is represented only by the
                        // exact outcome, never as a duplicate tool failure.
                    }
                    WorkActionKind::Verification => {
                        self.add_check_failure(CheckFailureRecord {
                            fact: action.fact.clone(),
                            raw_category: None,
                            operation,
                            coverage: summary_coverage.clone(),
                            scope_snapshot,
                        });
                    }
                    WorkActionKind::Command
                    | WorkActionKind::FileOperation
                    | WorkActionKind::FileEdit
                    | WorkActionKind::FileChange
                    | WorkActionKind::Mcp
                    | WorkActionKind::Tool => {
                        self.add_tool_failure(ToolFailureRecord {
                            fact: action.fact.clone(),
                            action_kind: action.kind,
                            result: action.result,
                            operation,
                            coverage: summary_coverage.clone(),
                            scope_snapshot,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    fn add_check_failure(&mut self, record: CheckFailureRecord) {
        let Some(identity) = fact_identity(&record.fact) else {
            self.invalid_inputs_ignored += 1;
            return;
        };
        match self.check_failures.entry(identity) {
            Entry::Vacant(entry) => {
                entry.insert(record);
            }
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                if existing.raw_category.is_none() && record.raw_category.is_some() {
                    existing.raw_category = record.raw_category;
                }
                if candidate_coverage_incomplete(&record.coverage)
                    && !candidate_coverage_incomplete(&existing.coverage)
                {
                    existing.coverage = record.coverage;
                }
            }
        }
    }

    fn add_tool_failure(&mut self, record: ToolFailureRecord) {
        let Some(identity) = fact_identity(&record.fact) else {
            self.invalid_inputs_ignored += 1;
            return;
        };
        match self.tool_failures.entry(identity) {
            Entry::Vacant(entry) => {
                entry.insert(record);
            }
            Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                if candidate_coverage_incomplete(&record.coverage)
                    && !candidate_coverage_incomplete(&existing.coverage)
                {
                    existing.coverage = record.coverage;
                }
            }
        }
    }

    fn add_capture(&mut self, capture: &CaptureCoverage) {
        if !capture.is_valid() {
            self.invalid_inputs_ignored += 1;
            return;
        }
        self.page_truncated |= capture.evidence.page_truncated;
        if capture.is_complete() {
            return;
        }
        self.capture_coverage_incomplete += 1;
        let scope = ExceptionScope {
            source_id: capture.scope.source_id.clone(),
            session_id: clean_optional(capture.scope.session_id.as_deref()),
            worker_id: clean_optional(capture.scope.worker_id.as_deref()),
            turn_id: clean_optional(capture.scope.turn_id.as_deref()),
        };
        let id = ExceptionCandidateId {
            category: ExceptionCategory::CollectionAttention,
            kind: ExceptionKind::IncompleteCaptureCoverage,
            scope: scope.clone(),
            anchor: ExceptionIdentityAnchor::Coverage,
        };
        insert_candidate(
            &mut self.candidates,
            ExceptionCandidate {
                id,
                category: ExceptionCategory::CollectionAttention,
                kind: ExceptionKind::IncompleteCaptureCoverage,
                scope,
                snapshot_id: capture.scope.snapshot_id.or(capture.evidence.snapshot_id),
                observed_at_unix_ns: None,
                evidence: Vec::new(),
                evidence_truncated: false,
                recorded_reason: SummaryValue::Unknown,
                coverage: capture_candidate_coverage(capture),
                detail: ExceptionDetail::Collection,
            },
        );
    }

    fn finish(self) -> ExceptionReduction {
        let ReductionBuilder {
            summaries_examined,
            capture_scopes_examined,
            invalid_inputs_ignored,
            summary_coverage_incomplete,
            capture_coverage_incomplete,
            page_truncated,
            mut candidates,
            check_failures,
            tool_failures,
            starts,
        } = self;

        let check_fact_ids: BTreeSet<FactIdentity> = check_failures.keys().cloned().collect();
        let mut check_groups: BTreeMap<FailureGroupKey, Vec<CheckFailureRecord>> = BTreeMap::new();
        for record in check_failures.into_values() {
            let Some(key) = failure_group_key(
                record.operation.clone(),
                &record.fact,
                record.raw_category.clone(),
            ) else {
                continue;
            };
            check_groups.entry(key).or_default().push(record);
        }
        let mut tool_groups: BTreeMap<FailureGroupKey, Vec<ToolFailureRecord>> = BTreeMap::new();
        for record in tool_failures.into_values() {
            if fact_identity(&record.fact).is_some_and(|id| check_fact_ids.contains(&id)) {
                continue;
            }
            let Some(key) = failure_group_key(record.operation.clone(), &record.fact, None) else {
                continue;
            };
            tool_groups.entry(key).or_default().push(record);
        }
        let check_operations: BTreeSet<OperationIdentity> = check_groups
            .keys()
            .filter_map(|key| match key {
                FailureGroupKey::Operation { operation, .. } => Some(operation.clone()),
                FailureGroupKey::Fact { .. } => None,
            })
            .collect();

        for (key, mut records) in check_groups {
            records.sort_by(|left, right| fact_order(&left.fact).cmp(&fact_order(&right.fact)));
            let Some(anchor) = records.last().cloned() else {
                continue;
            };
            let Some(scope) = scope_from_fact(&anchor.fact) else {
                continue;
            };
            let mut evidence = EvidenceCollector::default();
            evidence.push(
                EvidenceReferenceKind::Check,
                &anchor.fact,
                EvidenceReferenceRole::Primary,
            );
            for record in &records[..records.len().saturating_sub(1)] {
                evidence.push(
                    EvidenceReferenceKind::Check,
                    &record.fact,
                    EvidenceReferenceRole::Supporting,
                );
            }
            let operation = match &key {
                FailureGroupKey::Operation { operation, .. } => Some(operation.clone()),
                FailureGroupKey::Fact { .. } => None,
            };
            if let Some(operation) = &operation {
                if let Some(tool_records) = tool_groups.get(&FailureGroupKey::Operation {
                    operation: operation.clone(),
                    check_category: None,
                }) {
                    let mut sorted_tools = tool_records.clone();
                    sorted_tools.sort_by(|left, right| {
                        fact_order(&left.fact).cmp(&fact_order(&right.fact))
                    });
                    for tool in sorted_tools {
                        evidence.push(
                            EvidenceReferenceKind::Failure,
                            &tool.fact,
                            EvidenceReferenceRole::Supporting,
                        );
                    }
                }
                for start in sorted_unique_facts(starts.get(operation)) {
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &start,
                        EvidenceReferenceRole::Context,
                    );
                }
            }
            let (evidence_refs, evidence_truncated) = evidence.finish();
            let id = ExceptionCandidateId {
                category: ExceptionCategory::ReadyForReview,
                kind: ExceptionKind::RecordedCheckFailed,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: anchor.fact.event_id.clone(),
                    revision: anchor.fact.revision,
                },
            };
            insert_candidate(
                &mut candidates,
                ExceptionCandidate {
                    id,
                    category: ExceptionCategory::ReadyForReview,
                    kind: ExceptionKind::RecordedCheckFailed,
                    scope,
                    snapshot_id: anchor.fact.snapshot_id.or(anchor.scope_snapshot),
                    observed_at_unix_ns: fact_recorded_time(&anchor.fact),
                    evidence: evidence_refs,
                    evidence_truncated,
                    recorded_reason: SummaryValue::Unknown,
                    coverage: anchor.coverage,
                    detail: ExceptionDetail::RecordedCheckFailed {
                        category: anchor.raw_category.as_deref().map(safe_check_category),
                    },
                },
            );
        }

        for (key, mut records) in tool_groups {
            if let FailureGroupKey::Operation { operation, .. } = &key
                && check_operations.contains(operation)
            {
                continue;
            }
            records.sort_by(|left, right| fact_order(&left.fact).cmp(&fact_order(&right.fact)));
            let Some(anchor) = records.last().cloned() else {
                continue;
            };
            let Some(scope) = scope_from_fact(&anchor.fact) else {
                continue;
            };
            let mut evidence = EvidenceCollector::default();
            evidence.push(
                EvidenceReferenceKind::Failure,
                &anchor.fact,
                EvidenceReferenceRole::Primary,
            );
            for record in &records[..records.len().saturating_sub(1)] {
                evidence.push(
                    EvidenceReferenceKind::Failure,
                    &record.fact,
                    EvidenceReferenceRole::Supporting,
                );
            }
            if let FailureGroupKey::Operation { operation, .. } = &key {
                for start in sorted_unique_facts(starts.get(operation)) {
                    evidence.push(
                        EvidenceReferenceKind::Outcome,
                        &start,
                        EvidenceReferenceRole::Context,
                    );
                }
            }
            let (evidence_refs, evidence_truncated) = evidence.finish();
            let id = ExceptionCandidateId {
                category: ExceptionCategory::ReadyForReview,
                kind: ExceptionKind::RecordedToolFailed,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: anchor.fact.event_id.clone(),
                    revision: anchor.fact.revision,
                },
            };
            insert_candidate(
                &mut candidates,
                ExceptionCandidate {
                    id,
                    category: ExceptionCategory::ReadyForReview,
                    kind: ExceptionKind::RecordedToolFailed,
                    scope,
                    snapshot_id: anchor.fact.snapshot_id.or(anchor.scope_snapshot),
                    observed_at_unix_ns: fact_recorded_time(&anchor.fact),
                    evidence: evidence_refs,
                    evidence_truncated,
                    recorded_reason: SummaryValue::Unknown,
                    coverage: anchor.coverage,
                    detail: ExceptionDetail::RecordedToolFailed {
                        action_kind: anchor.action_kind,
                        result: anchor.result,
                    },
                },
            );
        }

        let mut ordered: Vec<ExceptionCandidate> = candidates.into_values().collect();
        ordered.sort_by(compare_candidates);
        let candidates_considered = ordered.len();
        let candidates_truncated = candidates_considered > MAX_EXCEPTION_CANDIDATES;
        if candidates_truncated {
            ordered.truncate(MAX_EXCEPTION_CANDIDATES);
        }
        let candidates_retained = ordered.len();
        let evidence_truncated = ordered.iter().any(|candidate| candidate.evidence_truncated);
        let mut reasons = BTreeSet::new();
        if page_truncated {
            reasons.insert(ExceptionCoverageReason::InputPageTruncated);
        }
        if summary_coverage_incomplete > 0 {
            reasons.insert(ExceptionCoverageReason::SummaryCoverageIncomplete);
        }
        if capture_coverage_incomplete > 0 {
            reasons.insert(ExceptionCoverageReason::CaptureCoverageIncomplete);
        }
        if candidates_truncated {
            reasons.insert(ExceptionCoverageReason::CandidateLimitReached);
        }
        if evidence_truncated {
            reasons.insert(ExceptionCoverageReason::EvidenceLimitReached);
        }
        if invalid_inputs_ignored > 0 {
            reasons.insert(ExceptionCoverageReason::InvalidInputIgnored);
        }
        ExceptionReduction {
            candidates: ordered,
            coverage: ExceptionSelectionCoverage {
                summaries_examined,
                capture_scopes_examined,
                invalid_inputs_ignored,
                summary_coverage_incomplete,
                capture_coverage_incomplete,
                candidates_considered,
                candidates_retained,
                page_truncated,
                candidates_truncated,
                evidence_truncated,
                reasons: reasons.into_iter().collect(),
            },
        }
    }
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value.filter(|part| !part.is_empty()).map(str::to_owned)
}

fn scope_from_fact(fact: &FactRef) -> Option<ExceptionScope> {
    let session_id = clean_optional(fact.session_id.as_deref())?;
    if fact.event_id.is_empty() {
        return None;
    }
    Some(ExceptionScope {
        source_id: fact.source_id.clone(),
        session_id: Some(session_id),
        worker_id: clean_optional(fact.worker_id.as_deref()),
        turn_id: clean_optional(fact.turn_id.as_deref()),
    })
}

fn fact_identity(fact: &FactRef) -> Option<FactIdentity> {
    let scope = scope_from_fact(fact)?;
    Some(FactIdentity {
        source_id: scope.source_id,
        session_id: scope.session_id?,
        worker_id: scope.worker_id,
        turn_id: scope.turn_id,
        event_id: fact.event_id.clone(),
        revision: fact.revision,
    })
}

fn operation_identity(fact: &FactRef) -> Option<OperationIdentity> {
    let scope = scope_from_fact(fact)?;
    let operation_id = clean_optional(fact.operation_id.as_deref())?;
    Some(OperationIdentity {
        source_id: scope.source_id,
        session_id: scope.session_id?,
        worker_id: scope.worker_id,
        turn_id: scope.turn_id,
        operation_id,
    })
}

fn summary_scope(summary: &WorkSummary) -> Option<ExceptionScope> {
    let session_id = clean_optional(Some(summary.scope.source_session.session_id.as_str()))?;
    let (worker_id, turn_id) = match &summary.scope.turn_worker {
        Some(turn_worker) => (
            clean_optional(turn_worker.worker_id.as_deref()),
            clean_optional(turn_worker.turn_id.as_deref()),
        ),
        None => (None, None),
    };
    Some(ExceptionScope {
        source_id: summary.scope.source_session.source_id.clone(),
        session_id: Some(session_id),
        worker_id,
        turn_id,
    })
}

fn summary_fact_in_scope(fact: &FactRef, summary: &WorkSummary) -> bool {
    let Some(fact_scope) = scope_from_fact(fact) else {
        return false;
    };
    if summary.scope.source_session.session_id.is_empty()
        || fact_scope.source_id != summary.scope.source_session.source_id
        || fact_scope.session_id.as_deref()
            != Some(summary.scope.source_session.session_id.as_str())
    {
        return false;
    }
    if let Some(turn_worker) = &summary.scope.turn_worker {
        if let Some(worker) = clean_optional(turn_worker.worker_id.as_deref())
            && fact_scope.worker_id.as_deref() != Some(worker.as_str())
        {
            return false;
        }
        if let Some(turn) = clean_optional(turn_worker.turn_id.as_deref())
            && fact_scope.turn_id.as_deref() != Some(turn.as_str())
        {
            return false;
        }
    }
    true
}

fn fact_recorded_time(fact: &FactRef) -> Option<u64> {
    fact.observed_at_unix_ns.filter(|time| *time != 0)
}

fn fact_order(fact: &FactRef) -> (bool, u64, &str, u32) {
    let time = fact_recorded_time(fact);
    (
        time.is_some(),
        time.unwrap_or(0),
        fact.event_id.as_str(),
        fact.revision,
    )
}

fn sorted_unique_facts(facts: Option<&Vec<FactRef>>) -> Vec<FactRef> {
    let Some(facts) = facts else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut unique = Vec::new();
    for fact in facts {
        if let Some(identity) = fact_identity(fact)
            && seen.insert(identity)
        {
            unique.push(fact.clone());
        }
    }
    unique.sort_by(|left, right| fact_order(left).cmp(&fact_order(right)));
    unique
}

fn failure_group_key(
    operation: Option<OperationIdentity>,
    fact: &FactRef,
    check_category: Option<String>,
) -> Option<FailureGroupKey> {
    if let Some(operation) = operation {
        return Some(FailureGroupKey::Operation {
            operation,
            check_category,
        });
    }
    fact_identity(fact).map(|fact| FailureGroupKey::Fact {
        fact,
        check_category,
    })
}

fn recorded_reason(reason_code: Option<&str>) -> SummaryValue<ExceptionReasonCode> {
    match reason_code {
        None => SummaryValue::Unknown,
        Some("") => SummaryValue::Unknown,
        Some(value) => match ExceptionReasonCode::parse(value) {
            Some(code) => SummaryValue::Known(code),
            None => SummaryValue::Withheld,
        },
    }
}

fn safe_check_category(category: &str) -> String {
    match category {
        "test" | "lint" | "build" => category.to_owned(),
        _ => "other".to_owned(),
    }
}

fn summary_coverage_incomplete(coverage: &EvidenceCoverage) -> bool {
    matches!(
        coverage.state,
        CoverageState::Partial | CoverageState::Unknown | CoverageState::Withheld
    ) || coverage.page_truncated
        || coverage.collection_truncated
}

fn summary_candidate_coverage(
    coverage: &EvidenceCoverage,
    section_truncated: bool,
) -> ExceptionCandidateCoverage {
    let mut reasons = Vec::new();
    for reason in &coverage.reasons {
        if !reasons.contains(reason) && reasons.len() < MAX_CAPTURE_REASONS {
            reasons.push(*reason);
        }
    }
    if section_truncated
        && !reasons.contains(&CoverageReason::CollectionLimitReached)
        && reasons.len() < MAX_CAPTURE_REASONS
    {
        reasons.push(CoverageReason::CollectionLimitReached);
    }
    let state = if section_truncated && coverage.state == CoverageState::Complete {
        CoverageState::Partial
    } else {
        coverage.state
    };
    ExceptionCandidateCoverage::Summary {
        state,
        page_truncated: coverage.page_truncated,
        collection_truncated: coverage.collection_truncated || section_truncated,
        reasons,
    }
}

fn capture_candidate_coverage(capture: &CaptureCoverage) -> ExceptionCandidateCoverage {
    let mut reasons = Vec::new();
    for reason in &capture.reasons {
        if !reasons.contains(reason) && reasons.len() < MAX_CAPTURE_REASONS {
            reasons.push(*reason);
        }
    }
    ExceptionCandidateCoverage::Capture {
        state: capture.state,
        evidence_state: capture.evidence.state,
        page_truncated: capture.evidence.page_truncated,
        collection_truncated: capture.evidence.collection_truncated,
        classes_truncated: capture.classes_truncated || capture.classes.len() > MAX_CAPTURE_CLASSES,
        classes: capture
            .classes
            .iter()
            .take(MAX_CAPTURE_CLASSES)
            .cloned()
            .collect(),
        reasons,
    }
}

fn candidate_coverage_incomplete(coverage: &ExceptionCandidateCoverage) -> bool {
    match coverage {
        ExceptionCandidateCoverage::Summary {
            state,
            page_truncated,
            collection_truncated,
            ..
        } => {
            matches!(
                state,
                CoverageState::Partial | CoverageState::Unknown | CoverageState::Withheld
            ) || *page_truncated
                || *collection_truncated
        }
        ExceptionCandidateCoverage::Capture {
            state,
            evidence_state,
            page_truncated,
            collection_truncated,
            classes_truncated,
            classes,
            ..
        } => {
            *state != CaptureState::Captured
                || *evidence_state != CoverageState::Complete
                || *page_truncated
                || *collection_truncated
                || *classes_truncated
                || classes
                    .iter()
                    .any(|class| class.state != CaptureState::Captured)
        }
    }
}

fn merge_evidence(
    target: &mut Vec<ExceptionEvidenceRef>,
    truncated: &mut bool,
    incoming: &[ExceptionEvidenceRef],
) {
    for reference in incoming {
        if target.contains(reference) {
            continue;
        }
        if target.len() >= MAX_EXCEPTION_EVIDENCE_REFS {
            *truncated = true;
            continue;
        }
        target.push(reference.clone());
    }
}

fn merge_candidate(existing: &mut ExceptionCandidate, incoming: ExceptionCandidate) {
    merge_evidence(
        &mut existing.evidence,
        &mut existing.evidence_truncated,
        &incoming.evidence,
    );
    existing.evidence_truncated |= incoming.evidence_truncated;
    if existing.snapshot_id.is_none() {
        existing.snapshot_id = incoming.snapshot_id;
    }
    if existing.observed_at_unix_ns.is_none() {
        existing.observed_at_unix_ns = incoming.observed_at_unix_ns;
    }
    if !candidate_coverage_incomplete(&existing.coverage)
        && candidate_coverage_incomplete(&incoming.coverage)
    {
        existing.coverage = incoming.coverage;
    }
    if matches!(existing.recorded_reason, SummaryValue::Unknown)
        && !matches!(incoming.recorded_reason, SummaryValue::Unknown)
    {
        existing.recorded_reason = incoming.recorded_reason;
    }
}

fn insert_candidate(
    candidates: &mut BTreeMap<ExceptionCandidateId, ExceptionCandidate>,
    candidate: ExceptionCandidate,
) {
    match candidates.entry(candidate.id.clone()) {
        Entry::Vacant(entry) => {
            entry.insert(candidate);
        }
        Entry::Occupied(mut entry) => {
            merge_candidate(entry.get_mut(), candidate);
        }
    }
}

fn category_order(category: ExceptionCategory) -> u8 {
    match category {
        // Running agents keep the current priority until UX qualification.
        ExceptionCategory::Working => 0,
        ExceptionCategory::NeedsResponse => 1,
        ExceptionCategory::ReadyForReview => 2,
        ExceptionCategory::CollectionAttention => 3,
    }
}

fn compare_known_time_desc(left: Option<u64>, right: Option<u64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_known_time_asc(left: Option<u64>, right: Option<u64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_candidates(left: &ExceptionCandidate, right: &ExceptionCandidate) -> Ordering {
    category_order(left.category)
        .cmp(&category_order(right.category))
        .then_with(|| match left.category {
            ExceptionCategory::Working | ExceptionCategory::ReadyForReview => {
                compare_known_time_desc(left.observed_at_unix_ns, right.observed_at_unix_ns)
                    .then_with(|| left.id.cmp(&right.id))
            }
            ExceptionCategory::NeedsResponse => {
                compare_known_time_asc(left.observed_at_unix_ns, right.observed_at_unix_ns)
                    .then_with(|| left.id.cmp(&right.id))
            }
            ExceptionCategory::CollectionAttention => left.id.cmp(&right.id),
        })
}

#[cfg(test)]
mod tests;
