//! Pure provider-neutral ordering of tasks by need for intervention.
//!
//! This module consumes already reduced [`ExceptionReduction`] candidates,
//! confirmed [`TurnLifecycle`] records and explicit [`EvidencedStall`] facts.
//! It deliberately does not read observations, storage, providers, wall-clock
//! time or UI labels. Every reason keeps its exact owner scope and fact
//! identity: source, session, optional worker, optional turn, candidate anchor
//! or stall fact.
//!
//! Priorities are closed and ordered separately from the older inbox category
//! order:
//! 1. explicit waits (`PendingRequest`);
//! 2. unresolved failures (`AgentFailed`, `AgentInterrupted`,
//!    `RecordedToolFailed`);
//! 3. evidenced stalls supplied with an exact scope and admitted fact;
//! 4. verification gaps (stale, failed, unknown or coverage-incomplete
//!    verification, and recorded check failures);
//! 5. working (`AgentRunning`);
//! 6. recent finished work (`AgentCompleted` with a passing verification and
//!    complete candidate coverage, filtered by the caller's explicit cutoff).
//!
//! A task owner is keyed by exact `(source, session, optional worker)`. Multiple
//! turns or candidates for that owner collapse into one task whose primary
//! reason is the highest-priority reason and whose secondary reasons stay
//! visible in stable order. Main-session and worker owners are distinct, and
//! identical session strings in different sources never join.
//!
//! Safety rules are explicit:
//! - quiet time alone never creates a stall or raises a task's priority;
//! - a failure proved recovered by an exact later lifecycle transition does
//!   not demand action;
//! - incomplete, partial, unknown or withheld capture is reported in separate
//!   [`MonitorHealth`] rather than becoming a task reason or an all-clear state;
//! - collection-attention candidates never enter the task ordering.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::evidence_contracts::CaptureState;
use crate::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateCoverage, ExceptionCandidateId, ExceptionCategory,
    ExceptionDetail, ExceptionIdentityAnchor, ExceptionKind, ExceptionReduction, ExceptionScope,
    ExceptionSelectionCoverage, MAX_EXCEPTION_CANDIDATES,
};
use crate::turn_lifecycle::{TurnKey, TurnLifecycle, TurnTransitionKind};
use crate::work_summary::{CoverageState, FactRef, VerificationStatus};
use crate::{ExtensionId, ReadSnapshot};

/// Maximum number of owner tasks returned in one bounded reduction.
pub const MAX_DECISION_TASKS: usize = MAX_EXCEPTION_CANDIDATES;
/// Maximum number of reasons retained per owner task, including the primary.
pub const MAX_DECISION_REASONS_PER_TASK: usize = 16;

/// Exact task owner identity. `worker_id = None` is the main-session owner and
/// never matches a named worker. Turn identity is deliberately absent because
/// one owner's turns are deduplicated into one task while retaining each exact
/// reason scope.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DecisionOwnerKey {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub worker_id: Option<String>,
}

impl DecisionOwnerKey {
    /// Return the exact owner key for a candidate or coverage scope. Missing or
    /// empty sessions and empty optional identities are rejected rather than
    /// coerced into another owner.
    pub fn from_scope(scope: &ExceptionScope) -> Option<Self> {
        let scope = exact_scope(scope)?;
        Some(Self {
            source_id: scope.source_id,
            session_id: scope.session_id?,
            worker_id: scope.worker_id,
        })
    }
}

/// Closed intervention priority. Declaration order is highest need first.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionPriority {
    ExplicitWait,
    UnresolvedFailure,
    EvidencedStall,
    VerificationGap,
    Working,
    RecentFinished,
}

impl DecisionPriority {
    pub const ALL: [Self; 6] = [
        Self::ExplicitWait,
        Self::UnresolvedFailure,
        Self::EvidencedStall,
        Self::VerificationGap,
        Self::Working,
        Self::RecentFinished,
    ];

    pub fn rank(self) -> u8 {
        match self {
            Self::ExplicitWait => 0,
            Self::UnresolvedFailure => 1,
            Self::EvidencedStall => 2,
            Self::VerificationGap => 3,
            Self::Working => 4,
            Self::RecentFinished => 5,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitWait => "explicit_wait",
            Self::UnresolvedFailure => "unresolved_failure",
            Self::EvidencedStall => "evidenced_stall",
            Self::VerificationGap => "verification_gap",
            Self::Working => "working",
            Self::RecentFinished => "recent_finished",
        }
    }
}

/// Closed source kind of one decision reason.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionReasonKind {
    Exception(ExceptionKind),
    EvidencedStall,
}

/// One exact reason why an owner task appears at its priority.
///
/// Exception-backed reasons carry the exact `ExceptionCandidateId` and its
/// scope. Stall reasons carry an explicit admitted fact whose scope was
/// validated against the exact scope. No reason is synthesized from elapsed
/// time or from an unrelated task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionReason {
    pub priority: DecisionPriority,
    pub kind: DecisionReasonKind,
    pub scope: ExceptionScope,
    pub candidate_id: Option<ExceptionCandidateId>,
    pub fact: Option<FactRef>,
    pub observed_at_unix_ns: Option<u64>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub coverage_incomplete: bool,
}

impl DecisionReason {
    pub fn candidate_id(&self) -> Option<&ExceptionCandidateId> {
        self.candidate_id.as_ref()
    }

    pub fn fact(&self) -> Option<&FactRef> {
        self.fact.as_ref()
    }
}

/// One deduplicated owner task ordered by need for intervention.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionTask {
    pub owner: DecisionOwnerKey,
    pub primary_reason: DecisionReason,
    /// Other distinct reasons for the same exact owner, ordered by the same
    /// stable reason comparison. Collection-attention candidates never appear.
    pub secondary_reasons: Vec<DecisionReason>,
    pub coverage_incomplete: bool,
    pub reasons_truncated: bool,
}

impl DecisionTask {
    pub fn priority(&self) -> DecisionPriority {
        self.primary_reason.priority
    }

    pub fn reasons(&self) -> impl Iterator<Item = &DecisionReason> {
        std::iter::once(&self.primary_reason).chain(self.secondary_reasons.iter())
    }
}

/// Explicit caller-supplied evidence that an owner is stalled. The fact must
/// belong to the exact scope (source, session, optional worker and optional
/// turn). Nothing in this module infers a stall from silence or elapsed time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvidencedStall {
    pub scope: ExceptionScope,
    pub fact: FactRef,
}

/// Separate monitor-health state. It never changes a task's priority.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum MonitorHealthState {
    /// Every examined scope had complete evidence and no collection attention.
    Clear,
    /// Evidence was partial, truncated, invalid or had incomplete coverage.
    Degraded,
    /// Capture state or coverage was unknown, unavailable, withheld,
    /// unsupported, metadata-only, or nothing was examined. Never all-clear.
    Unknown,
}

impl MonitorHealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Degraded => "degraded",
            Self::Unknown => "unknown",
        }
    }
}

/// One collection-attention candidate kept out of task ordering and reported
/// separately with its exact scope and coverage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorAttention {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub kind: ExceptionKind,
    pub snapshot_id: Option<ReadSnapshot>,
    pub coverage: ExceptionCandidateCoverage,
}

/// Capture and collection health for the same reduction, separate from owner
/// task priorities. Callers must not render `Unknown` or `Degraded` as an
/// all-clear state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorHealth {
    pub state: MonitorHealthState,
    pub attention: Vec<MonitorAttention>,
    pub coverage: ExceptionSelectionCoverage,
}

impl MonitorHealth {
    pub fn is_clear(&self) -> bool {
        self.state == MonitorHealthState::Clear
    }
}

/// Bounded result of ordering owners by need for intervention.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionPriorityReduction {
    pub tasks: Vec<DecisionTask>,
    pub monitor_health: MonitorHealth,
    /// Invalid candidate scopes or stall records ignored at intake.
    pub ignored_inputs: usize,
    pub tasks_truncated: bool,
}

/// Reduce exception candidates, lifecycle recoveries and explicit stall facts
/// into bounded owner tasks plus separate monitor health.
///
/// `recent_finished_cutoff_unix_ns` is an explicit inclusive lower bound on
/// the recorded finish time. `None` omits all finished tasks (they do not need
/// intervention), and a finished candidate with no recorded time is never
/// called recent. Older finished tasks are omitted as well.
pub fn reduce_decision_priorities(
    reduction: &ExceptionReduction,
    lifecycles: &[TurnLifecycle],
    evidenced_stalls: &[EvidencedStall],
    recent_finished_cutoff_unix_ns: Option<u64>,
) -> DecisionPriorityReduction {
    let lifecycle_by_key: BTreeMap<&TurnKey, &TurnLifecycle> =
        lifecycles.iter().map(|turn| (&turn.key, turn)).collect();
    let mut ignored_inputs = 0_usize;
    let mut reasons_by_owner: BTreeMap<DecisionOwnerKey, Vec<DecisionReason>> = BTreeMap::new();
    let mut attention = Vec::new();

    for candidate in &reduction.candidates {
        if candidate.kind.category() == ExceptionCategory::CollectionAttention {
            attention.push(monitor_attention(candidate));
            continue;
        }
        if candidate.id.category != candidate.category
            || candidate.id.kind != candidate.kind
            || candidate.id.scope != candidate.scope
        {
            ignored_inputs += 1;
            continue;
        }
        let Some(scope) = exact_scope(&candidate.scope) else {
            ignored_inputs += 1;
            continue;
        };
        let Some(owner) = DecisionOwnerKey::from_scope(&scope) else {
            ignored_inputs += 1;
            continue;
        };
        let Some(priority) =
            classify_candidate(candidate, &lifecycle_by_key, recent_finished_cutoff_unix_ns)
        else {
            continue;
        };
        let reason = DecisionReason {
            priority,
            kind: DecisionReasonKind::Exception(candidate.kind),
            scope: scope.clone(),
            candidate_id: Some(candidate.id.clone()),
            fact: None,
            observed_at_unix_ns: candidate.observed_at_unix_ns.filter(|time| *time != 0),
            snapshot_id: candidate.snapshot_id,
            coverage_incomplete: !candidate_coverage_complete(&candidate.coverage),
        };
        reasons_by_owner.entry(owner).or_default().push(reason);
    }

    for stall in evidenced_stalls {
        let Some(scope) = exact_scope(&stall.scope) else {
            ignored_inputs += 1;
            continue;
        };
        if !fact_matches_scope(&stall.fact, &scope) {
            ignored_inputs += 1;
            continue;
        }
        let Some(owner) = DecisionOwnerKey::from_scope(&scope) else {
            ignored_inputs += 1;
            continue;
        };
        let reason = DecisionReason {
            priority: DecisionPriority::EvidencedStall,
            kind: DecisionReasonKind::EvidencedStall,
            scope,
            candidate_id: None,
            fact: Some(stall.fact.clone()),
            observed_at_unix_ns: stall.fact.observed_at_unix_ns.filter(|time| *time != 0),
            snapshot_id: stall.fact.snapshot_id,
            coverage_incomplete: false,
        };
        reasons_by_owner.entry(owner).or_default().push(reason);
    }

    let mut tasks = Vec::with_capacity(reasons_by_owner.len());
    for (owner, reasons) in reasons_by_owner {
        let mut unique: Vec<DecisionReason> = Vec::with_capacity(reasons.len());
        for reason in reasons {
            if !unique.contains(&reason) {
                unique.push(reason);
            }
        }
        unique.sort_by(compare_reasons);
        let coverage_incomplete = unique.iter().any(|reason| reason.coverage_incomplete);
        let reasons_truncated = unique.len() > MAX_DECISION_REASONS_PER_TASK;
        if reasons_truncated {
            unique.truncate(MAX_DECISION_REASONS_PER_TASK);
        }
        let Some(primary_reason) = unique.first().cloned() else {
            continue;
        };
        if !unique.is_empty() {
            unique.remove(0);
        }
        tasks.push(DecisionTask {
            owner,
            primary_reason,
            secondary_reasons: unique,
            coverage_incomplete,
            reasons_truncated,
        });
    }
    tasks.sort_by(compare_tasks);
    let tasks_truncated = tasks.len() > MAX_DECISION_TASKS;
    if tasks_truncated {
        tasks.truncate(MAX_DECISION_TASKS);
    }

    attention.sort_by(|left, right| left.candidate_id.cmp(&right.candidate_id));
    let monitor_state = monitor_health_state(reduction, &attention);
    DecisionPriorityReduction {
        tasks,
        monitor_health: MonitorHealth {
            state: monitor_state,
            attention,
            coverage: reduction.coverage.clone(),
        },
        ignored_inputs,
        tasks_truncated,
    }
}

fn monitor_attention(candidate: &ExceptionCandidate) -> MonitorAttention {
    MonitorAttention {
        candidate_id: candidate.id.clone(),
        scope: candidate.scope.clone(),
        kind: candidate.kind,
        snapshot_id: candidate.snapshot_id,
        coverage: candidate.coverage.clone(),
    }
}

fn classify_candidate(
    candidate: &ExceptionCandidate,
    lifecycles: &BTreeMap<&TurnKey, &TurnLifecycle>,
    recent_finished_cutoff_unix_ns: Option<u64>,
) -> Option<DecisionPriority> {
    match candidate.kind {
        ExceptionKind::PendingRequest => Some(DecisionPriority::ExplicitWait),
        ExceptionKind::AgentRunning => Some(DecisionPriority::Working),
        ExceptionKind::AgentFailed | ExceptionKind::AgentInterrupted => {
            (!failure_recovered(candidate, lifecycles))
                .then_some(DecisionPriority::UnresolvedFailure)
        }
        ExceptionKind::RecordedToolFailed => Some(DecisionPriority::UnresolvedFailure),
        ExceptionKind::RecordedCheckFailed | ExceptionKind::AgentCompletedWithStaleCheck => {
            Some(DecisionPriority::VerificationGap)
        }
        ExceptionKind::AgentCompleted => match &candidate.detail {
            ExceptionDetail::Completed { verification, .. } => {
                if *verification != VerificationStatus::Passed
                    || !candidate_coverage_complete(&candidate.coverage)
                {
                    Some(DecisionPriority::VerificationGap)
                } else if is_recent_finished(
                    candidate.observed_at_unix_ns,
                    recent_finished_cutoff_unix_ns,
                ) {
                    Some(DecisionPriority::RecentFinished)
                } else {
                    None
                }
            }
            // A completed candidate without completed detail cannot prove a
            // passing verification, so keep it visible as a verification gap.
            _ => Some(DecisionPriority::VerificationGap),
        },
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => None,
    }
}

fn is_recent_finished(observed_at_unix_ns: Option<u64>, cutoff: Option<u64>) -> bool {
    let Some(observed_at) = observed_at_unix_ns.filter(|time| *time != 0) else {
        return false;
    };
    cutoff.is_some_and(|cutoff| observed_at >= cutoff)
}

/// A lifecycle failure is recovered only when the exact same turn and exact
/// failed/interrupted transition fact are followed by a resumed or completed
/// transition. Another turn, another owner or another fact never suppresses a
/// failure.
fn failure_recovered(
    candidate: &ExceptionCandidate,
    lifecycles: &BTreeMap<&TurnKey, &TurnLifecycle>,
) -> bool {
    let Some(scope) = exact_scope(&candidate.scope) else {
        return false;
    };
    let Some(turn_key) = turn_key_from_scope(&scope) else {
        return false;
    };
    let Some(lifecycle) = lifecycles.get(&turn_key) else {
        return false;
    };
    let ExceptionIdentityAnchor::Fact { event_id, revision } = &candidate.id.anchor else {
        return false;
    };
    let expected_transition = match candidate.kind {
        ExceptionKind::AgentFailed => TurnTransitionKind::Failed,
        ExceptionKind::AgentInterrupted => TurnTransitionKind::Interrupted,
        _ => return false,
    };
    let Some(index) = lifecycle.transitions.iter().position(|transition| {
        transition.kind == expected_transition
            && transition.fact.event_id == *event_id
            && transition.fact.revision == *revision
            && fact_matches_turn_key(&transition.fact, &turn_key)
    }) else {
        return false;
    };
    lifecycle.transitions[index + 1..].iter().any(|transition| {
        matches!(
            transition.kind,
            TurnTransitionKind::Resumed | TurnTransitionKind::Completed
        )
    })
}

fn candidate_coverage_complete(coverage: &ExceptionCandidateCoverage) -> bool {
    match coverage {
        ExceptionCandidateCoverage::Summary {
            state,
            page_truncated,
            collection_truncated,
            ..
        } => {
            !matches!(
                state,
                CoverageState::Partial | CoverageState::Unknown | CoverageState::Withheld
            ) && !*page_truncated
                && !*collection_truncated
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
            *state == CaptureState::Captured
                && *evidence_state == CoverageState::Complete
                && !*page_truncated
                && !*collection_truncated
                && !*classes_truncated
                && classes
                    .iter()
                    .all(|class| class.state == CaptureState::Captured)
        }
    }
}

fn coverage_is_uncertain(coverage: &ExceptionCandidateCoverage) -> bool {
    match coverage {
        ExceptionCandidateCoverage::Summary { state, .. } => {
            matches!(state, CoverageState::Unknown | CoverageState::Withheld)
        }
        ExceptionCandidateCoverage::Capture {
            state,
            evidence_state,
            classes,
            ..
        } => {
            matches!(
                state,
                CaptureState::Unknown
                    | CaptureState::Unavailable
                    | CaptureState::Unsupported
                    | CaptureState::MetadataOnly
            ) || matches!(
                evidence_state,
                CoverageState::Unknown | CoverageState::Withheld
            ) || classes.iter().any(|class| {
                matches!(
                    class.state,
                    CaptureState::Unknown
                        | CaptureState::Unavailable
                        | CaptureState::Unsupported
                        | CaptureState::MetadataOnly
                )
            })
        }
    }
}

fn monitor_health_state(
    reduction: &ExceptionReduction,
    attention: &[MonitorAttention],
) -> MonitorHealthState {
    let coverage = &reduction.coverage;
    let examined = coverage.summaries_examined + coverage.capture_scopes_examined > 0;
    if !examined && attention.is_empty() && reduction.candidates.is_empty() {
        return MonitorHealthState::Unknown;
    }
    let uncertain_attention = attention
        .iter()
        .any(|entry| coverage_is_uncertain(&entry.coverage));
    let uncertain_candidate = reduction
        .candidates
        .iter()
        .any(|candidate| coverage_is_uncertain(&candidate.coverage));
    if uncertain_attention || uncertain_candidate {
        return MonitorHealthState::Unknown;
    }
    let incomplete_candidate = reduction
        .candidates
        .iter()
        .any(|candidate| !candidate_coverage_complete(&candidate.coverage));
    if !coverage.is_complete() || !attention.is_empty() || incomplete_candidate {
        MonitorHealthState::Degraded
    } else {
        MonitorHealthState::Clear
    }
}

fn exact_scope(scope: &ExceptionScope) -> Option<ExceptionScope> {
    if scope.source_id.as_str().is_empty() {
        return None;
    }
    let session_id = scope
        .session_id
        .as_deref()
        .filter(|session| !session.is_empty())?
        .to_owned();
    let worker_id = exact_optional(scope.worker_id.as_deref())?.map(str::to_owned);
    let turn_id = exact_optional(scope.turn_id.as_deref())?.map(str::to_owned);
    Some(ExceptionScope {
        source_id: scope.source_id.clone(),
        session_id: Some(session_id),
        worker_id,
        turn_id,
    })
}

fn exact_optional(value: Option<&str>) -> Option<Option<&str>> {
    match value {
        None => Some(None),
        Some("") => None,
        Some(value) => Some(Some(value)),
    }
}

fn turn_key_from_scope(scope: &ExceptionScope) -> Option<TurnKey> {
    let scope = exact_scope(scope)?;
    Some(TurnKey {
        source_id: scope.source_id,
        session_id: scope.session_id?,
        worker_id: scope.worker_id,
        turn_id: scope.turn_id?,
    })
}

fn fact_matches_scope(fact: &FactRef, scope: &ExceptionScope) -> bool {
    let Some(scope) = exact_scope(scope) else {
        return false;
    };
    let Some(fact_worker) = exact_optional(fact.worker_id.as_deref()) else {
        return false;
    };
    let Some(fact_turn) = exact_optional(fact.turn_id.as_deref()) else {
        return false;
    };
    !fact.event_id.is_empty()
        && fact.source_id == scope.source_id
        && fact.session_id.as_deref() == scope.session_id.as_deref()
        && fact_worker == scope.worker_id.as_deref()
        && fact_turn == scope.turn_id.as_deref()
}

fn fact_matches_turn_key(fact: &FactRef, key: &TurnKey) -> bool {
    fact.source_id == key.source_id
        && fact.session_id.as_deref() == Some(key.session_id.as_str())
        && exact_optional(fact.worker_id.as_deref()) == Some(key.worker_id.as_deref())
        && fact.turn_id.as_deref() == Some(key.turn_id.as_str())
}

fn compare_known_time_asc_unknown_last(left: Option<u64>, right: Option<u64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_known_time_desc_unknown_last(left: Option<u64>, right: Option<u64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_reason_time(left: &DecisionReason, right: &DecisionReason) -> Ordering {
    match left.priority {
        DecisionPriority::ExplicitWait => {
            compare_known_time_asc_unknown_last(left.observed_at_unix_ns, right.observed_at_unix_ns)
        }
        _ => compare_known_time_desc_unknown_last(
            left.observed_at_unix_ns,
            right.observed_at_unix_ns,
        ),
    }
}

fn compare_snapshot(left: Option<ReadSnapshot>, right: Option<ReadSnapshot>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.to_string().cmp(&right.to_string()),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_fact(left: &FactRef, right: &FactRef) -> Ordering {
    left.source_id
        .cmp(&right.source_id)
        .then_with(|| left.session_id.cmp(&right.session_id))
        .then_with(|| left.worker_id.cmp(&right.worker_id))
        .then_with(|| left.turn_id.cmp(&right.turn_id))
        .then_with(|| left.operation_id.cmp(&right.operation_id))
        .then_with(|| left.event_id.cmp(&right.event_id))
        .then_with(|| left.revision.cmp(&right.revision))
        .then_with(|| left.observed_at_unix_ns.cmp(&right.observed_at_unix_ns))
        .then_with(|| compare_snapshot(left.snapshot_id, right.snapshot_id))
}

fn compare_optional_fact(left: Option<&FactRef>, right: Option<&FactRef>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => compare_fact(left, right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_reasons(left: &DecisionReason, right: &DecisionReason) -> Ordering {
    left.priority
        .cmp(&right.priority)
        .then_with(|| compare_reason_time(left, right))
        .then_with(|| left.kind.cmp(&right.kind))
        .then_with(|| left.candidate_id.cmp(&right.candidate_id))
        .then_with(|| left.scope.cmp(&right.scope))
        .then_with(|| compare_optional_fact(left.fact.as_ref(), right.fact.as_ref()))
        .then_with(|| compare_snapshot(left.snapshot_id, right.snapshot_id))
        .then_with(|| left.coverage_incomplete.cmp(&right.coverage_incomplete))
}

fn compare_tasks(left: &DecisionTask, right: &DecisionTask) -> Ordering {
    let priority = left
        .primary_reason
        .priority
        .cmp(&right.primary_reason.priority);
    priority
        .then_with(|| match left.primary_reason.priority {
            DecisionPriority::ExplicitWait => compare_known_time_asc_unknown_last(
                left.primary_reason.observed_at_unix_ns,
                right.primary_reason.observed_at_unix_ns,
            ),
            _ => compare_known_time_desc_unknown_last(
                left.primary_reason.observed_at_unix_ns,
                right.primary_reason.observed_at_unix_ns,
            ),
        })
        .then_with(|| left.owner.cmp(&right.owner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_contracts::{CaptureCoverage, CaptureScope};
    use crate::exception_candidates::{
        ExceptionCoverageReason, ExceptionSelectionCoverage, reduce_exception_candidates,
    };
    use crate::turn_lifecycle::reduce_turn_lifecycles;
    use crate::work_summary::{
        ActionResult, EvidenceCoverage, OutcomeState, PendingRequestReason, SummaryValue,
        WorkActionKind,
    };
    use crate::{Observation, ObservationIdentity, ObservationKind};

    const SRC: &str = "harness.synthetic-decision-a";
    const OTHER_SRC: &str = "harness.synthetic-decision-b";
    const SESSION: &str = "session-shared";
    const WORKER: &str = "worker-a";
    const TURN: &str = "turn-1";

    fn source(id: &str) -> ExtensionId {
        ExtensionId::parse(id).expect("synthetic source id")
    }

    fn scope(
        source_id: &str,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> ExceptionScope {
        ExceptionScope {
            source_id: source(source_id),
            session_id: Some(session_id.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
        }
    }

    fn fact(
        source_id: &str,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        event_id: &str,
        revision: u32,
        at: u64,
    ) -> FactRef {
        FactRef {
            source_id: source(source_id),
            session_id: Some(session_id.to_owned()),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: None,
            event_id: event_id.to_owned(),
            revision,
            observed_at_unix_ns: (at != 0).then_some(at),
            snapshot_id: None,
        }
    }

    fn complete_coverage() -> ExceptionCandidateCoverage {
        ExceptionCandidateCoverage::Summary {
            state: CoverageState::Complete,
            page_truncated: false,
            collection_truncated: false,
            reasons: Vec::new(),
        }
    }

    fn partial_coverage() -> ExceptionCandidateCoverage {
        ExceptionCandidateCoverage::Summary {
            state: CoverageState::Partial,
            page_truncated: false,
            collection_truncated: true,
            reasons: Vec::new(),
        }
    }

    fn detail_for(kind: ExceptionKind) -> ExceptionDetail {
        match kind {
            ExceptionKind::PendingRequest => ExceptionDetail::PendingRequest {
                reason: PendingRequestReason::Approval,
                kind: None,
                seen: Some(false),
            },
            ExceptionKind::AgentRunning => ExceptionDetail::Lifecycle {
                state: OutcomeState::Running,
            },
            ExceptionKind::AgentFailed => ExceptionDetail::Lifecycle {
                state: OutcomeState::Failed,
            },
            ExceptionKind::AgentInterrupted => ExceptionDetail::Lifecycle {
                state: OutcomeState::Interrupted,
            },
            ExceptionKind::AgentCompleted => ExceptionDetail::Completed {
                verification: VerificationStatus::Passed,
                checks_truncated: false,
            },
            ExceptionKind::AgentCompletedWithStaleCheck => ExceptionDetail::Completed {
                verification: VerificationStatus::Stale,
                checks_truncated: false,
            },
            ExceptionKind::RecordedCheckFailed => ExceptionDetail::RecordedCheckFailed {
                category: Some("test".into()),
            },
            ExceptionKind::RecordedToolFailed => ExceptionDetail::RecordedToolFailed {
                action_kind: WorkActionKind::Command,
                result: ActionResult::Failed,
            },
            ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => {
                ExceptionDetail::Collection
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn candidate_with(
        source_id: &str,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        kind: ExceptionKind,
        event_id: &str,
        revision: u32,
        observed_at: Option<u64>,
        detail: ExceptionDetail,
        coverage: ExceptionCandidateCoverage,
    ) -> ExceptionCandidate {
        let scope = scope(source_id, session_id, worker_id, turn_id);
        let category = kind.category();
        ExceptionCandidate {
            id: ExceptionCandidateId {
                category,
                kind,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: event_id.to_owned(),
                    revision,
                },
            },
            category,
            kind,
            scope,
            snapshot_id: None,
            observed_at_unix_ns: observed_at,
            evidence: Vec::new(),
            evidence_truncated: false,
            recorded_reason: SummaryValue::Unknown,
            coverage,
            detail,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn candidate(
        source_id: &str,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        kind: ExceptionKind,
        event_id: &str,
        revision: u32,
        observed_at: Option<u64>,
    ) -> ExceptionCandidate {
        candidate_with(
            source_id,
            session_id,
            worker_id,
            turn_id,
            kind,
            event_id,
            revision,
            observed_at,
            detail_for(kind),
            complete_coverage(),
        )
    }

    fn reduction_with(
        candidates: Vec<ExceptionCandidate>,
        summaries_examined: usize,
        capture_scopes_examined: usize,
        page_truncated: bool,
    ) -> ExceptionReduction {
        let summary_coverage_incomplete = candidates
            .iter()
            .filter(|candidate| candidate.kind == ExceptionKind::IncompleteSummaryCoverage)
            .count();
        let capture_coverage_incomplete = candidates
            .iter()
            .filter(|candidate| candidate.kind == ExceptionKind::IncompleteCaptureCoverage)
            .count();
        let mut reasons = Vec::new();
        if page_truncated {
            reasons.push(ExceptionCoverageReason::InputPageTruncated);
        }
        if summary_coverage_incomplete > 0 {
            reasons.push(ExceptionCoverageReason::SummaryCoverageIncomplete);
        }
        if capture_coverage_incomplete > 0 {
            reasons.push(ExceptionCoverageReason::CaptureCoverageIncomplete);
        }
        let candidates_considered = candidates.len();
        let candidates_retained = candidates.len();
        ExceptionReduction {
            candidates,
            coverage: ExceptionSelectionCoverage {
                summaries_examined,
                capture_scopes_examined,
                invalid_inputs_ignored: 0,
                summary_coverage_incomplete,
                capture_coverage_incomplete,
                candidates_considered,
                candidates_retained,
                page_truncated,
                candidates_truncated: false,
                evidence_truncated: false,
                reasons,
            },
        }
    }

    fn reduction_from(candidates: Vec<ExceptionCandidate>) -> ExceptionReduction {
        let examined = candidates
            .iter()
            .filter(|candidate| candidate.scope.session_id.is_some())
            .count()
            .max(1);
        reduction_with(candidates, examined, 0, false)
    }

    fn capture_coverage(
        state: CaptureState,
        evidence_state: CoverageState,
        session_id: Option<&str>,
    ) -> CaptureCoverage {
        CaptureCoverage {
            scope: CaptureScope {
                source_id: source(SRC),
                session_id: session_id.map(str::to_owned),
                worker_id: None,
                turn_id: None,
                snapshot_id: None,
            },
            state,
            evidence: EvidenceCoverage {
                state: evidence_state,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: None,
                receipt_sequence: None,
                snapshot_id: None,
                reasons: Vec::new(),
            },
            classes: Vec::new(),
            classes_truncated: false,
            reasons: Vec::new(),
        }
    }

    fn lifecycle_observation(event_id: &str, at: u64, state: &str) -> Observation {
        let mut identity = ObservationIdentity::session(SESSION);
        identity.worker_id = Some(WORKER.to_owned());
        identity.turn_id = Some(TURN.to_owned());
        Observation {
            harness_id: source(SRC),
            event_id: event_id.to_owned(),
            revision: 0,
            identity,
            observed_at_unix_ns: at,
            kind: ObservationKind::Lifecycle {
                state: state.to_owned(),
                reason_code: None,
            },
        }
    }

    #[test]
    fn orders_priorities_and_drops_old_finished_work() {
        let wait = candidate(
            SRC,
            "s-wait",
            None,
            None,
            ExceptionKind::PendingRequest,
            "wait-1",
            0,
            Some(50),
        );
        let failed = candidate(
            SRC,
            "s-fail",
            None,
            None,
            ExceptionKind::AgentFailed,
            "fail-1",
            0,
            Some(30),
        );
        let gap = candidate(
            SRC,
            "s-gap",
            None,
            None,
            ExceptionKind::AgentCompletedWithStaleCheck,
            "gap-1",
            0,
            Some(10),
        );
        let working = candidate(
            SRC,
            "s-work",
            None,
            None,
            ExceptionKind::AgentRunning,
            "work-1",
            0,
            Some(5),
        );
        let recent = candidate(
            SRC,
            "s-done",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done-1",
            0,
            Some(1_000),
        );
        let old = candidate(
            SRC,
            "s-old",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "old-1",
            0,
            Some(500),
        );
        let stall = EvidencedStall {
            scope: scope(SRC, "s-stall", None, None),
            fact: fact(SRC, "s-stall", None, None, "stall-1", 0, 20),
        };
        let result = reduce_decision_priorities(
            &reduction_from(vec![recent, working, gap, failed, wait, old]),
            &[],
            &[stall],
            Some(900),
        );
        let priorities: Vec<DecisionPriority> =
            result.tasks.iter().map(DecisionTask::priority).collect();
        assert_eq!(
            priorities,
            vec![
                DecisionPriority::ExplicitWait,
                DecisionPriority::UnresolvedFailure,
                DecisionPriority::EvidencedStall,
                DecisionPriority::VerificationGap,
                DecisionPriority::Working,
                DecisionPriority::RecentFinished,
            ]
        );
        assert!(
            result
                .tasks
                .iter()
                .all(|task| task.owner.session_id != "s-old")
        );
        assert_eq!(
            result.tasks[2].primary_reason.kind,
            DecisionReasonKind::EvidencedStall
        );
        assert_eq!(
            result.tasks[2]
                .primary_reason
                .fact
                .as_ref()
                .unwrap()
                .event_id,
            "stall-1"
        );
        assert_eq!(result.monitor_health.state, MonitorHealthState::Clear);
    }

    #[test]
    fn quiet_working_task_never_becomes_a_stall_without_evidence() {
        let working = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some(TURN),
            ExceptionKind::AgentRunning,
            "work-quiet",
            0,
            Some(1),
        );
        let result =
            reduce_decision_priorities(&reduction_from(vec![working]), &[], &[], Some(10_000_000));
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].priority(), DecisionPriority::Working);
        assert_eq!(
            result.tasks[0].primary_reason.kind,
            DecisionReasonKind::Exception(ExceptionKind::AgentRunning)
        );

        let stall = EvidencedStall {
            scope: scope(SRC, SESSION, Some(WORKER), Some(TURN)),
            fact: fact(SRC, SESSION, Some(WORKER), Some(TURN), "stall-fact", 1, 1),
        };
        let stalled = reduce_decision_priorities(
            &reduction_from(vec![candidate(
                SRC,
                SESSION,
                Some(WORKER),
                Some(TURN),
                ExceptionKind::AgentRunning,
                "work-quiet",
                0,
                Some(1),
            )]),
            &[],
            &[stall],
            Some(10_000_000),
        );
        assert_eq!(stalled.tasks.len(), 1);
        assert_eq!(
            stalled.tasks[0].priority(),
            DecisionPriority::EvidencedStall
        );
        assert_eq!(stalled.tasks[0].secondary_reasons.len(), 1);
        assert_eq!(
            stalled.tasks[0].secondary_reasons[0].kind,
            DecisionReasonKind::Exception(ExceptionKind::AgentRunning)
        );
        assert_eq!(
            stalled.tasks[0].secondary_reasons[0].observed_at_unix_ns,
            Some(1)
        );
    }

    #[test]
    fn deduplicates_exact_owner_and_retains_secondary_reasons() {
        let failed = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some("turn-1"),
            ExceptionKind::AgentFailed,
            "fail-1",
            2,
            Some(50),
        );
        let wait = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some("turn-2"),
            ExceptionKind::PendingRequest,
            "wait-1",
            1,
            Some(40),
        );
        let working = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some("turn-3"),
            ExceptionKind::AgentRunning,
            "work-1",
            0,
            Some(60),
        );
        let collection = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            None,
            ExceptionKind::IncompleteSummaryCoverage,
            "summary-gap",
            0,
            None,
        );
        let result = reduce_decision_priorities(
            &reduction_with(vec![failed, wait, working, collection], 4, 0, false),
            &[],
            &[],
            None,
        );
        assert_eq!(result.tasks.len(), 1);
        let task = &result.tasks[0];
        assert_eq!(task.owner.source_id, source(SRC));
        assert_eq!(task.owner.session_id, SESSION);
        assert_eq!(task.owner.worker_id.as_deref(), Some(WORKER));
        assert_eq!(task.priority(), DecisionPriority::ExplicitWait);
        assert_eq!(task.primary_reason.scope.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(task.secondary_reasons.len(), 2);
        let secondary_priorities: Vec<DecisionPriority> = task
            .secondary_reasons
            .iter()
            .map(|reason| reason.priority)
            .collect();
        assert_eq!(
            secondary_priorities,
            vec![
                DecisionPriority::UnresolvedFailure,
                DecisionPriority::Working,
            ]
        );
        assert_eq!(
            task.secondary_reasons[0]
                .candidate_id
                .as_ref()
                .unwrap()
                .anchor,
            ExceptionIdentityAnchor::Fact {
                event_id: "fail-1".into(),
                revision: 2,
            }
        );
        assert_eq!(
            task.secondary_reasons[0].scope.turn_id.as_deref(),
            Some("turn-1")
        );
        assert_eq!(
            task.secondary_reasons[1].scope.turn_id.as_deref(),
            Some("turn-3")
        );
        assert!(task.reasons().all(|reason| reason.kind
            != DecisionReasonKind::Exception(ExceptionKind::IncompleteSummaryCoverage)));
        assert_eq!(result.monitor_health.attention.len(), 1);
        assert_eq!(
            result.monitor_health.attention[0].kind,
            ExceptionKind::IncompleteSummaryCoverage
        );
        assert_ne!(result.monitor_health.state, MonitorHealthState::Clear);
        assert!(!result.monitor_health.is_clear());
    }

    #[test]
    fn exact_identity_never_joins_sources_workers_or_missing_sessions() {
        let left = candidate(
            SRC,
            SESSION,
            None,
            Some("turn-main"),
            ExceptionKind::PendingRequest,
            "wait-a",
            0,
            Some(10),
        );
        let right = candidate(
            OTHER_SRC,
            SESSION,
            None,
            Some("turn-main"),
            ExceptionKind::PendingRequest,
            "wait-b",
            0,
            Some(10),
        );
        let worker = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some("turn-main"),
            ExceptionKind::PendingRequest,
            "wait-worker",
            0,
            Some(10),
        );
        let other_worker = candidate(
            SRC,
            SESSION,
            Some("worker-b"),
            Some("turn-main"),
            ExceptionKind::PendingRequest,
            "wait-other-worker",
            0,
            Some(10),
        );
        let mut missing_session = candidate(
            SRC,
            SESSION,
            None,
            None,
            ExceptionKind::PendingRequest,
            "wait-no-session",
            0,
            Some(10),
        );
        missing_session.scope.session_id = None;
        missing_session.id.scope.session_id = None;

        let result = reduce_decision_priorities(
            &reduction_from(vec![left, right, worker, other_worker, missing_session]),
            &[],
            &[],
            None,
        );
        assert_eq!(result.ignored_inputs, 1);
        assert_eq!(result.tasks.len(), 4);
        let owners: Vec<DecisionOwnerKey> =
            result.tasks.iter().map(|task| task.owner.clone()).collect();
        assert!(owners.contains(&DecisionOwnerKey {
            source_id: source(SRC),
            session_id: SESSION.into(),
            worker_id: None,
        }));
        assert!(owners.contains(&DecisionOwnerKey {
            source_id: source(OTHER_SRC),
            session_id: SESSION.into(),
            worker_id: None,
        }));
        assert!(owners.contains(&DecisionOwnerKey {
            source_id: source(SRC),
            session_id: SESSION.into(),
            worker_id: Some(WORKER.into()),
        }));
        assert!(owners.contains(&DecisionOwnerKey {
            source_id: source(SRC),
            session_id: SESSION.into(),
            worker_id: Some("worker-b".into()),
        }));
        assert!(
            DecisionOwnerKey::from_scope(&ExceptionScope {
                source_id: source(SRC),
                session_id: None,
                worker_id: None,
                turn_id: None,
            })
            .is_none()
        );
        assert!(DecisionOwnerKey::from_scope(&scope(SRC, SESSION, Some(""), None)).is_none());
    }

    #[test]
    fn recovered_failure_alone_does_not_demand_action() {
        let observations = vec![
            lifecycle_observation("start", 10, "running"),
            lifecycle_observation("failed", 20, "failed"),
            lifecycle_observation("resumed", 30, "running"),
            lifecycle_observation("completed", 40, "completed"),
        ];
        let refs: Vec<&Observation> = observations.iter().collect();
        let lifecycles = reduce_turn_lifecycles(&refs, None, false);
        assert_eq!(lifecycles.len(), 1);
        let failed = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some(TURN),
            ExceptionKind::AgentFailed,
            "failed",
            0,
            Some(20),
        );
        let result = reduce_decision_priorities(
            &reduction_from(vec![failed.clone()]),
            &lifecycles,
            &[],
            Some(0),
        );
        assert!(result.tasks.is_empty());
        assert_eq!(result.ignored_inputs, 0);
    }

    #[test]
    fn failure_recovery_requires_exact_turn_and_exact_failed_fact() {
        let observations = vec![
            lifecycle_observation("start", 10, "running"),
            lifecycle_observation("failed", 20, "failed"),
            lifecycle_observation("completed", 40, "completed"),
        ];
        let refs: Vec<&Observation> = observations.iter().collect();
        let lifecycles = reduce_turn_lifecycles(&refs, None, false);

        let wrong_event = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some(TURN),
            ExceptionKind::AgentFailed,
            "other-failed-fact",
            0,
            Some(20),
        );
        let wrong_turn = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some("turn-other"),
            ExceptionKind::AgentFailed,
            "failed",
            0,
            Some(20),
        );
        let wrong_worker = candidate(
            SRC,
            SESSION,
            Some("worker-other"),
            Some(TURN),
            ExceptionKind::AgentFailed,
            "failed",
            0,
            Some(20),
        );
        let result = reduce_decision_priorities(
            &reduction_from(vec![wrong_event, wrong_turn, wrong_worker]),
            &lifecycles,
            &[],
            None,
        );
        // wrong_event and wrong_turn share the same exact owner and collapse
        // into one task with two secondary reasons; wrong_worker is distinct.
        assert_eq!(result.tasks.len(), 2);
        assert!(
            result
                .tasks
                .iter()
                .all(|task| task.priority() == DecisionPriority::UnresolvedFailure)
        );
        assert_eq!(
            result
                .tasks
                .iter()
                .map(|task| task.reasons().count())
                .sum::<usize>(),
            3
        );
    }

    #[test]
    fn latest_failure_without_later_recovery_remains_unresolved() {
        let observations = vec![
            lifecycle_observation("start", 10, "running"),
            lifecycle_observation("failed", 20, "failed"),
            lifecycle_observation("resumed", 30, "running"),
            lifecycle_observation("failed-again", 40, "failed"),
        ];
        let refs: Vec<&Observation> = observations.iter().collect();
        let lifecycles = reduce_turn_lifecycles(&refs, None, false);
        let latest_failure = candidate(
            SRC,
            SESSION,
            Some(WORKER),
            Some(TURN),
            ExceptionKind::AgentFailed,
            "failed-again",
            0,
            Some(40),
        );
        let result = reduce_decision_priorities(
            &reduction_from(vec![latest_failure]),
            &lifecycles,
            &[],
            None,
        );
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(
            result.tasks[0].priority(),
            DecisionPriority::UnresolvedFailure
        );
    }

    #[test]
    fn evidenced_stalls_require_exact_scope_and_fact_identity() {
        let stall_scope = scope(SRC, SESSION, Some(WORKER), Some(TURN));
        let valid = EvidencedStall {
            scope: stall_scope.clone(),
            fact: fact(SRC, SESSION, Some(WORKER), Some(TURN), "stall", 3, 100),
        };
        let duplicate = valid.clone();
        let wrong_source = EvidencedStall {
            scope: stall_scope.clone(),
            fact: fact(
                OTHER_SRC,
                SESSION,
                Some(WORKER),
                Some(TURN),
                "stall",
                3,
                100,
            ),
        };
        let wrong_worker = EvidencedStall {
            scope: stall_scope.clone(),
            fact: fact(SRC, SESSION, None, Some(TURN), "stall", 3, 100),
        };
        let wrong_turn = EvidencedStall {
            scope: stall_scope.clone(),
            fact: fact(
                SRC,
                SESSION,
                Some(WORKER),
                Some("turn-other"),
                "stall",
                3,
                100,
            ),
        };
        let mut empty_scope = stall_scope;
        empty_scope.worker_id = Some(String::new());

        let result = reduce_decision_priorities(
            &reduction_from(Vec::new()),
            &[],
            &[
                valid,
                duplicate,
                wrong_source,
                wrong_worker,
                wrong_turn,
                EvidencedStall {
                    scope: empty_scope,
                    fact: fact(SRC, SESSION, Some(WORKER), Some(TURN), "stall", 3, 100),
                },
            ],
            None,
        );
        assert_eq!(result.ignored_inputs, 4);
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].priority(), DecisionPriority::EvidencedStall);
        assert_eq!(result.tasks[0].secondary_reasons.len(), 0);
        let fact = result.tasks[0].primary_reason.fact.as_ref().unwrap();
        assert_eq!(fact.source_id, source(SRC));
        assert_eq!(fact.worker_id.as_deref(), Some(WORKER));
        assert_eq!(fact.turn_id.as_deref(), Some(TURN));
        assert_eq!(fact.event_id, "stall");
        assert_eq!(fact.revision, 3);
        assert_eq!(
            result.tasks[0].primary_reason.observed_at_unix_ns,
            Some(100)
        );
    }

    #[test]
    fn verification_gap_cases_never_report_all_clear() {
        let unknown = candidate_with(
            SRC,
            "s-unknown",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done-unknown",
            0,
            Some(1_000),
            ExceptionDetail::Completed {
                verification: VerificationStatus::Unknown,
                checks_truncated: false,
            },
            complete_coverage(),
        );
        let failed_check = candidate(
            SRC,
            "s-check",
            None,
            None,
            ExceptionKind::RecordedCheckFailed,
            "check-failed",
            0,
            Some(1_000),
        );
        let stale_check = candidate(
            SRC,
            "s-stale",
            None,
            None,
            ExceptionKind::AgentCompletedWithStaleCheck,
            "stale-check",
            0,
            Some(1_000),
        );
        let tool_failed = candidate(
            SRC,
            "s-tool",
            None,
            None,
            ExceptionKind::RecordedToolFailed,
            "tool-failed",
            0,
            Some(1_000),
        );
        let partial_pass = candidate_with(
            SRC,
            "s-partial",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "partial-pass",
            0,
            Some(1_000),
            ExceptionDetail::Completed {
                verification: VerificationStatus::Passed,
                checks_truncated: false,
            },
            partial_coverage(),
        );
        let result = reduce_decision_priorities(
            &reduction_from(vec![
                unknown,
                failed_check,
                stale_check,
                tool_failed,
                partial_pass,
            ]),
            &[],
            &[],
            Some(0),
        );
        assert_eq!(result.tasks.len(), 5);
        let priority_for = |session: &str| {
            result
                .tasks
                .iter()
                .find(|task| task.owner.session_id == session)
                .map(DecisionTask::priority)
        };
        assert_eq!(
            priority_for("s-unknown"),
            Some(DecisionPriority::VerificationGap)
        );
        assert_eq!(
            priority_for("s-check"),
            Some(DecisionPriority::VerificationGap)
        );
        assert_eq!(
            priority_for("s-stale"),
            Some(DecisionPriority::VerificationGap)
        );
        assert_eq!(
            priority_for("s-tool"),
            Some(DecisionPriority::UnresolvedFailure)
        );
        assert_eq!(
            priority_for("s-partial"),
            Some(DecisionPriority::VerificationGap)
        );
        assert!(
            result
                .tasks
                .iter()
                .find(|task| task.owner.session_id == "s-partial")
                .unwrap()
                .coverage_incomplete
        );
        assert_ne!(result.monitor_health.state, MonitorHealthState::Clear);
    }

    #[test]
    fn uncertain_or_partial_capture_is_separate_monitor_health() {
        let complete = capture_coverage(CaptureState::Captured, CoverageState::Complete, None);
        let complete_reduction = reduce_exception_candidates(&[], &[complete], false);
        let clear = reduce_decision_priorities(&complete_reduction, &[], &[], None);
        assert!(clear.tasks.is_empty());
        assert_eq!(clear.monitor_health.state, MonitorHealthState::Clear);
        assert!(clear.monitor_health.is_clear());

        let empty = reduce_exception_candidates(&[], &[], false);
        let no_evidence = reduce_decision_priorities(&empty, &[], &[], None);
        assert_eq!(
            no_evidence.monitor_health.state,
            MonitorHealthState::Unknown
        );

        let unknown_capture = capture_coverage(
            CaptureState::Unknown,
            CoverageState::Complete,
            Some(SESSION),
        );
        let unknown_reduction = reduce_exception_candidates(&[], &[unknown_capture], false);
        let unknown = reduce_decision_priorities(&unknown_reduction, &[], &[], None);
        assert!(unknown.tasks.is_empty());
        assert_eq!(unknown.monitor_health.state, MonitorHealthState::Unknown);
        assert_eq!(unknown.monitor_health.attention.len(), 1);
        assert_eq!(
            unknown.monitor_health.attention[0].kind,
            ExceptionKind::IncompleteCaptureCoverage
        );
        assert!(!unknown.monitor_health.is_clear());

        let partial_capture = capture_coverage(
            CaptureState::Partial,
            CoverageState::Complete,
            Some(SESSION),
        );
        let partial_reduction = reduce_exception_candidates(&[], &[partial_capture], false);
        let partial = reduce_decision_priorities(&partial_reduction, &[], &[], None);
        assert!(partial.tasks.is_empty());
        assert_eq!(partial.monitor_health.state, MonitorHealthState::Degraded);
        assert_eq!(partial.monitor_health.attention.len(), 1);
        assert!(!partial.monitor_health.is_clear());
    }

    #[test]
    fn stable_tie_breaks_and_input_order_independence() {
        let wait_late = candidate(
            SRC,
            "s-wait-late",
            None,
            None,
            ExceptionKind::PendingRequest,
            "wait-late",
            0,
            Some(20),
        );
        let wait_early = candidate(
            SRC,
            "s-wait-early",
            None,
            None,
            ExceptionKind::PendingRequest,
            "wait-early",
            0,
            Some(10),
        );
        let wait_unknown = candidate(
            SRC,
            "s-wait-unknown",
            None,
            None,
            ExceptionKind::PendingRequest,
            "wait-unknown",
            0,
            None,
        );
        let fail_b = candidate(
            SRC,
            "s-fail-b",
            None,
            None,
            ExceptionKind::AgentFailed,
            "fail-b",
            0,
            Some(100),
        );
        let fail_a = candidate(
            SRC,
            "s-fail-a",
            None,
            None,
            ExceptionKind::AgentFailed,
            "fail-a",
            0,
            Some(100),
        );
        let fail_older = candidate(
            SRC,
            "s-fail-old",
            None,
            None,
            ExceptionKind::AgentFailed,
            "fail-old",
            0,
            Some(50),
        );
        let done_old = candidate(
            SRC,
            "s-done-old",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done-old",
            0,
            Some(1_000),
        );
        let done_new = candidate(
            SRC,
            "s-done-new",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done-new",
            0,
            Some(2_000),
        );

        let forward = reduce_decision_priorities(
            &reduction_from(vec![
                wait_late.clone(),
                wait_early.clone(),
                wait_unknown.clone(),
                fail_b.clone(),
                fail_a.clone(),
                fail_older.clone(),
                done_old.clone(),
                done_new.clone(),
            ]),
            &[],
            &[],
            Some(900),
        );
        let reverse = reduce_decision_priorities(
            &reduction_from(vec![
                wait_unknown,
                wait_early,
                wait_late,
                fail_older,
                fail_a,
                fail_b,
                done_new,
                done_old,
            ]),
            &[],
            &[],
            Some(900),
        );
        assert_eq!(forward.tasks, reverse.tasks);
        let session_order: Vec<&str> = forward
            .tasks
            .iter()
            .map(|task| task.owner.session_id.as_str())
            .collect();
        assert_eq!(
            session_order,
            vec![
                "s-wait-early",
                "s-wait-late",
                "s-wait-unknown",
                "s-fail-a",
                "s-fail-b",
                "s-fail-old",
                "s-done-new",
                "s-done-old",
            ]
        );
    }

    #[test]
    fn recent_finished_requires_explicit_cutoff_and_recorded_time() {
        let no_cutoff = candidate(
            SRC,
            "s-done",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done",
            0,
            Some(5_000),
        );
        let result =
            reduce_decision_priorities(&reduction_from(vec![no_cutoff.clone()]), &[], &[], None);
        assert!(result.tasks.is_empty());

        let missing_time = candidate(
            SRC,
            "s-missing",
            None,
            None,
            ExceptionKind::AgentCompleted,
            "done-missing",
            0,
            None,
        );
        let result = reduce_decision_priorities(
            &reduction_from(vec![no_cutoff, missing_time]),
            &[],
            &[],
            Some(1_000),
        );
        assert_eq!(result.tasks.len(), 1);
        assert_eq!(result.tasks[0].owner.session_id, "s-done");
        assert_eq!(result.tasks[0].priority(), DecisionPriority::RecentFinished);
    }

    #[test]
    fn bounded_task_output_is_stable() {
        let candidates: Vec<ExceptionCandidate> = (0..MAX_DECISION_TASKS + 3)
            .map(|index| {
                candidate(
                    SRC,
                    &format!("s-{index:03}"),
                    None,
                    None,
                    ExceptionKind::PendingRequest,
                    &format!("wait-{index:03}"),
                    0,
                    Some(10),
                )
            })
            .collect();
        let result = reduce_decision_priorities(&reduction_from(candidates), &[], &[], None);
        assert_eq!(result.tasks.len(), MAX_DECISION_TASKS);
        assert!(result.tasks_truncated);
        assert_eq!(result.tasks[0].owner.session_id, "s-000");
        assert_eq!(
            result.tasks[MAX_DECISION_TASKS - 1].owner.session_id,
            format!("s-{:03}", MAX_DECISION_TASKS - 1)
        );
    }
}
