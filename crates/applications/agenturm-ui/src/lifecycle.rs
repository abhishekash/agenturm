//! Provider-neutral lifecycle and attention assessment.
//!
//! This module publishes one evidence hierarchy for the Agents list, Review
//! inspector and Activity surfaces. It consumes only admitted, provider-neutral
//! records: the newest applicable turn owns the current run state, terminal
//! turn outcomes supersede older open waits, explicit approval and input requests
//! stay distinct, and delegated worker failures remain attention items without
//! replacing a newer running parent turn.
//!
//! Two concerns deliberately stay separate:
//!
//! - Collector delay/backlog/collection limits describe the saved snapshot,
//!   never agent health or lifecycle state.
//! - Silence and elapsed time never prove a stall. Only explicit admitted stall
//!   evidence produces a stalled assessment.
//!
//! Every attention item carries a concrete reason and a concrete next action.

use std::collections::BTreeSet;

use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::turn_lifecycle::TurnLifecycle;
use agenturm_kernel::work_summary::OutcomeState;

use crate::{RecordedSession, RequestEntry, WorkerOutcome};

/// Closed lifecycle vocabulary for one recorded run after evidence reduction.
///
/// The first seven variants are the operator-facing states shared by list,
/// header, outcome and review surfaces. Compatibility variants preserve legacy
/// recorded states without promoting them into active work or failures.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum LifecycleState {
    Working,
    WaitingForInput,
    WaitingForApproval,
    WaitingForResponse,
    Completed,
    Failed,
    Interrupted,
    Paused,
    Blocked,
    Cancelled,
    Inactive,
    Unconfirmed,
}

impl LifecycleState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::WaitingForInput => "Waiting for input",
            Self::WaitingForApproval => "Waiting for approval",
            Self::WaitingForResponse => "Waiting for a response",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::Paused => "Paused",
            Self::Blocked => "Blocked",
            Self::Cancelled => "Cancelled",
            Self::Inactive => "Inactive",
            Self::Unconfirmed => "Unconfirmed",
        }
    }

    /// Short badge vocabulary used by the classic roster. `None` means the
    /// evidence does not establish a badge (never invent a status label).
    pub const fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Working => Some("Working"),
            Self::WaitingForInput => Some("Input"),
            Self::WaitingForApproval => Some("Approval"),
            Self::WaitingForResponse => Some("Request"),
            Self::Completed => Some("Ready"),
            Self::Failed => Some("Failed"),
            Self::Interrupted => Some("Interrupt"),
            Self::Paused => Some("Paused"),
            Self::Blocked => Some("Blocked"),
            Self::Cancelled => Some("Cancelled"),
            Self::Inactive => Some("Inactive"),
            Self::Unconfirmed => None,
        }
    }

    /// States that require operator attention by themselves. Delegated worker
    /// failures and explicit stall evidence are added as separate attention
    /// items without changing this state.
    pub const fn needs_attention(self) -> bool {
        matches!(
            self,
            Self::WaitingForInput
                | Self::WaitingForApproval
                | Self::WaitingForResponse
                | Self::Failed
                | Self::Interrupted
                | Self::Blocked
        )
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Interrupted | Self::Cancelled
        )
    }

    pub const fn is_working(self) -> bool {
        matches!(self, Self::Working)
    }

    /// Explicit open requests may refine these non-terminal states into a
    /// typed wait. A recorded terminal result is never rewritten as waiting by
    /// an older request.
    const fn accepts_explicit_wait(self) -> bool {
        matches!(
            self,
            Self::Working
                | Self::WaitingForResponse
                | Self::Unconfirmed
                | Self::Paused
                | Self::Blocked
        )
    }

    /// Classify a raw admitted lifecycle string. Unknown values stay `None`
    /// rather than becoming invented status labels.
    pub fn from_recorded_state(raw: &str) -> Option<Self> {
        let parsed = RecordedRunState::parse(raw);
        (parsed != RecordedRunState::Unknown).then(|| parsed.lifecycle_state())
    }
}

/// Normalized recorded lifecycle state before pending-request refinement.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RecordedRunState {
    Running,
    Waiting,
    Completed,
    Failed,
    Interrupted,
    Paused,
    Blocked,
    Cancelled,
    Inactive,
    Unknown,
}

impl RecordedRunState {
    /// Parse only generic lifecycle vocabulary. Provider-specific parsing
    /// belongs in the owning harness, never here.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" | "started" | "restored" | "working" | "active" | "in_progress"
            | "claimed" => Self::Running,
            "waiting" => Self::Waiting,
            "completed" | "ended" => Self::Completed,
            "failed" | "error" => Self::Failed,
            "interrupted" => Self::Interrupted,
            "paused" => Self::Paused,
            "blocked" => Self::Blocked,
            "cancelled" | "canceled" => Self::Cancelled,
            "idle" | "stopped" | "closed" => Self::Inactive,
            _ => Self::Unknown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
            Self::Inactive => "inactive",
            Self::Unknown => "unknown",
        }
    }

    pub const fn lifecycle_state(self) -> LifecycleState {
        match self {
            Self::Running => LifecycleState::Working,
            Self::Waiting => LifecycleState::WaitingForResponse,
            Self::Completed => LifecycleState::Completed,
            Self::Failed => LifecycleState::Failed,
            Self::Interrupted => LifecycleState::Interrupted,
            Self::Paused => LifecycleState::Paused,
            Self::Blocked => LifecycleState::Blocked,
            Self::Cancelled => LifecycleState::Cancelled,
            Self::Inactive => LifecycleState::Inactive,
            Self::Unknown => LifecycleState::Unconfirmed,
        }
    }

    pub const fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted)
    }

    pub fn from_outcome_state(state: OutcomeState) -> Self {
        match state {
            OutcomeState::Running => Self::Running,
            OutcomeState::Completed => Self::Completed,
            OutcomeState::Failed => Self::Failed,
            OutcomeState::Interrupted => Self::Interrupted,
            OutcomeState::Paused => Self::Paused,
            OutcomeState::Unknown => Self::Unknown,
        }
    }
}

/// Concrete next action attached to an attention item or collection status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SuggestedAction {
    pub kind: SuggestedActionKind,
    pub label: &'static str,
    pub key: Option<char>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuggestedActionKind {
    ApproveOrDeny,
    AnswerInput,
    RespondToRequest,
    InspectFailedTurn,
    InspectInterruptedTurn,
    InspectBlockedTurn,
    InspectWorkerFailure,
    InspectStall,
    ReloadCollection,
    WaitForCollection,
    InspectCollection,
    OpenActivity,
    OpenReview,
}

impl SuggestedActionKind {
    pub const fn action(self) -> SuggestedAction {
        let (label, key) = match self {
            Self::ApproveOrDeny => ("Approve or deny the request in the agent terminal", None),
            Self::AnswerInput => ("Answer the request in the agent terminal", None),
            Self::RespondToRequest => {
                ("Respond to the pending request in the agent terminal", None)
            }
            Self::InspectFailedTurn => ("Inspect the failed turn's evidence", Some('s')),
            Self::InspectInterruptedTurn => {
                ("Inspect the interrupted turn's last activity", Some('s'))
            }
            Self::InspectBlockedTurn => ("Inspect the blocked turn's evidence", Some('s')),
            Self::InspectWorkerFailure => ("Inspect the delegated worker failure", Some('s')),
            Self::InspectStall => (
                "Inspect the stalled operation's latest recorded activity",
                Some('s'),
            ),
            Self::ReloadCollection => ("Run explicit collection, then reopen diagnostics", None),
            Self::WaitForCollection => (
                "Wait for queued collection to catch up, then reopen diagnostics",
                None,
            ),
            Self::InspectCollection => (
                "Inspect collection status; saved history stays readable",
                None,
            ),
            Self::OpenActivity => ("Open Activity for the retained worker outcomes", Some('s')),
            Self::OpenReview => ("Open Review to check the recorded evidence", None),
        };
        SuggestedAction {
            kind: self,
            label,
            key,
        }
    }
}

/// Why an item is surfaced. Every item maps to a concrete next action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttentionKind {
    WaitingForApproval,
    WaitingForInput,
    WaitingForResponse,
    Failed,
    Interrupted,
    Blocked,
    WorkerFailed,
    WorkerInterrupted,
    WorkerOutcomesTruncated,
    Stalled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleAttention {
    pub kind: AttentionKind,
    /// Concrete human reason; never empty.
    pub reason: String,
    pub next_action: SuggestedAction,
}

/// Collector-side condition for the saved snapshot. This is intentionally
/// disjoint from agent lifecycle and attention.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollectionCondition {
    Current,
    Delayed,
    Backlog,
    Limited,
}

impl CollectionCondition {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Current => "Collector current",
            Self::Delayed => "Collector delayed",
            Self::Backlog => "Collector backlog",
            Self::Limited => "Collection limited",
        }
    }

    pub const fn is_agent_health(self) -> bool {
        false
    }

    pub const fn next_action(self) -> Option<SuggestedAction> {
        match self {
            Self::Current => None,
            Self::Delayed => Some(SuggestedActionKind::ReloadCollection.action()),
            Self::Backlog => Some(SuggestedActionKind::WaitForCollection.action()),
            Self::Limited => Some(SuggestedActionKind::InspectCollection.action()),
        }
    }
}

/// Bounded collector signals supplied by the caller. Missing/false signals do
/// not fabricate collector trouble; explicit delayed/backlog signals never
/// alter agent lifecycle.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CollectionSignals {
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub request_status_unknown: bool,
    pub collector_delayed: bool,
    pub collector_backlog: bool,
    pub source_error: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollectionStatus {
    pub condition: CollectionCondition,
    pub detail: String,
    pub next_action: Option<SuggestedAction>,
}

/// Explicit stall evidence only. Elapsed silence never creates `Stalled`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum StallStatus {
    #[default]
    NotStalled,
    Stalled {
        reason: String,
        next_action: SuggestedAction,
    },
}

impl StallStatus {
    pub fn is_stalled(&self) -> bool {
        matches!(self, Self::Stalled { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::NotStalled => None,
            Self::Stalled { reason, .. } => Some(reason),
        }
    }

    pub fn next_action(&self) -> Option<&SuggestedAction> {
        match self {
            Self::NotStalled => None,
            Self::Stalled { next_action, .. } => Some(next_action),
        }
    }
}

/// One turn lifecycle snapshot. `first_observed_at_unix_ns` identifies when the
/// turn became visible and is used for turn recency, so a late event from an
/// older turn cannot replace a newer turn's state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnEvidence {
    pub turn_id: Option<String>,
    pub worker_id: Option<String>,
    pub state: RecordedRunState,
    pub recorded_state: String,
    pub reason: Option<String>,
    pub first_observed_at_unix_ns: Option<u64>,
    pub observed_at_unix_ns: u64,
}

impl TurnEvidence {
    pub fn new(state: RecordedRunState, observed_at_unix_ns: u64) -> Self {
        Self {
            turn_id: None,
            worker_id: None,
            state,
            recorded_state: state.as_str().to_owned(),
            reason: None,
            first_observed_at_unix_ns: None,
            observed_at_unix_ns,
        }
    }

    pub fn parse_recorded(raw: &str, observed_at_unix_ns: u64) -> Self {
        let state = RecordedRunState::parse(raw);
        Self {
            state,
            recorded_state: raw.trim().to_owned(),
            ..Self::new(state, observed_at_unix_ns)
        }
    }

    pub fn with_turn_id(mut self, turn_id: impl Into<String>) -> Self {
        let turn_id = turn_id.into();
        self.turn_id = (!turn_id.trim().is_empty()).then_some(turn_id);
        self
    }

    pub fn with_worker_id(mut self, worker_id: impl Into<String>) -> Self {
        let worker_id = worker_id.into();
        self.worker_id = (!worker_id.trim().is_empty()).then_some(worker_id);
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        self.reason = (!reason.trim().is_empty()).then_some(reason);
        self
    }

    pub fn with_first_observed_at(mut self, at_unix_ns: u64) -> Self {
        self.first_observed_at_unix_ns = Some(at_unix_ns);
        self
    }

    /// Adapt the shared kernel turn reduction into UI evidence.
    pub fn from_turn_lifecycle(turn: &TurnLifecycle) -> Self {
        let state = RecordedRunState::parse(&turn.outcome.recorded_state);
        Self {
            turn_id: Some(turn.key.turn_id.clone()),
            worker_id: turn.key.worker_id.clone(),
            state,
            recorded_state: turn.outcome.recorded_state.clone(),
            reason: turn.outcome.reason_code.clone(),
            first_observed_at_unix_ns: (turn.first_observed_at_unix_ns > 0)
                .then_some(turn.first_observed_at_unix_ns),
            observed_at_unix_ns: turn
                .outcome
                .fact
                .observed_at_unix_ns
                .unwrap_or(turn.last_observed_at_unix_ns),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingRequestEvidence {
    pub turn_id: Option<String>,
    pub worker_id: Option<String>,
    pub kind: Option<NativeRequestKind>,
    pub reason: Option<String>,
    pub seen: bool,
    pub event_id: Option<String>,
    pub observed_at_unix_ns: u64,
}

impl PendingRequestEvidence {
    pub fn new(kind: Option<NativeRequestKind>, observed_at_unix_ns: u64) -> Self {
        Self {
            turn_id: None,
            worker_id: None,
            kind,
            reason: None,
            seen: false,
            event_id: None,
            observed_at_unix_ns,
        }
    }

    pub fn with_turn_id(mut self, turn_id: impl Into<String>) -> Self {
        let turn_id = turn_id.into();
        self.turn_id = (!turn_id.trim().is_empty()).then_some(turn_id);
        self
    }

    pub fn with_worker_id(mut self, worker_id: impl Into<String>) -> Self {
        let worker_id = worker_id.into();
        self.worker_id = (!worker_id.trim().is_empty()).then_some(worker_id);
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        self.reason = (!reason.trim().is_empty()).then_some(reason);
        self
    }

    pub fn with_event_id(mut self, event_id: impl Into<String>) -> Self {
        let event_id = event_id.into();
        self.event_id = (!event_id.trim().is_empty()).then_some(event_id);
        self
    }

    pub fn seen(mut self, seen: bool) -> Self {
        self.seen = seen;
        self
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkerFailureEvidence {
    pub worker_id: String,
    pub turn_id: Option<String>,
    pub state: RecordedRunState,
    pub reason: Option<String>,
}

impl WorkerFailureEvidence {
    pub fn new(worker_id: impl Into<String>, state: RecordedRunState) -> Self {
        Self {
            worker_id: worker_id.into(),
            turn_id: None,
            state,
            reason: None,
        }
    }

    pub fn with_turn_id(mut self, turn_id: impl Into<String>) -> Self {
        let turn_id = turn_id.into();
        self.turn_id = (!turn_id.trim().is_empty()).then_some(turn_id);
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        self.reason = (!reason.trim().is_empty()).then_some(reason);
        self
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LifecycleInput {
    /// Turn lifecycle evidence for this run. Multiple turns may be supplied;
    /// only the newest applicable turn establishes the current state.
    pub turns: Vec<TurnEvidence>,
    /// Explicit pending requests. They refine a non-terminal turn into a
    /// typed wait and are ignored for a newer terminal result or older turn.
    pub pending_requests: Vec<PendingRequestEvidence>,
    /// Confirmed delegated worker failures/interruptions. They stay attention
    /// items without replacing the parent run's current state.
    pub worker_failures: Vec<WorkerFailureEvidence>,
    pub worker_failures_truncated: bool,
    /// Explicit admitted stall evidence only. Never inferred from silence.
    pub evidenced_stall_reason: Option<String>,
    pub collection: CollectionSignals,
}

/// One complete lifecycle/attention assessment for a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleAssessment {
    pub state: LifecycleState,
    /// Concrete explanation for the current state; never empty.
    pub reason: String,
    /// Newest applicable turn identity, when established.
    pub current_turn_id: Option<String>,
    /// Original admitted lifecycle string behind the current state, if any.
    pub recorded_state: Option<String>,
    /// Ordered attention items. Each has a concrete reason and next action.
    pub attention: Vec<LifecycleAttention>,
    /// Explicit stall evidence only; quiet work remains `NotStalled`.
    pub stall: StallStatus,
    /// Collector condition, kept separate from agent health.
    pub collection: CollectionStatus,
}

impl LifecycleAssessment {
    pub const fn label(&self) -> &'static str {
        self.state.label()
    }

    pub fn needs_attention(&self) -> bool {
        self.state.needs_attention() || !self.attention.is_empty()
    }

    pub fn primary_attention(&self) -> Option<&LifecycleAttention> {
        self.attention.first()
    }

    pub fn next_action(&self) -> Option<&SuggestedAction> {
        self.attention.first().map(|item| &item.next_action)
    }

    pub fn is_stalled(&self) -> bool {
        self.stall.is_stalled()
    }

    pub const fn collection_condition(&self) -> CollectionCondition {
        self.collection.condition
    }
}

struct GroupedTurn {
    turn_id: Option<String>,
    worker_id: Option<String>,
    state: RecordedRunState,
    recorded_state: String,
    reason: Option<String>,
    first_observed_at_unix_ns: u64,
    observed_at_unix_ns: u64,
}

impl GroupedTurn {
    fn recency_key(&self) -> (u64, u64, Option<&str>, Option<&str>) {
        (
            self.first_observed_at_unix_ns,
            self.observed_at_unix_ns,
            self.turn_id.as_deref(),
            self.worker_id.as_deref(),
        )
    }
}

/// Assess one run from explicit provider-neutral evidence.
pub fn assess_lifecycle(input: &LifecycleInput) -> LifecycleAssessment {
    let collection = assess_collection(input.collection);
    let stall = assess_stall(input.evidenced_stall_reason.as_deref());
    let selected_turn = select_current_turn(&input.turns);
    let mut attention = Vec::new();

    let (state, reason, current_turn_id, recorded_state) =
        if let Some(turn) = selected_turn.as_ref() {
            let base_state = turn.state.lifecycle_state();
            let current_turn_id = turn.turn_id.clone();
            let recorded_state = Some(turn.recorded_state.clone());
            if base_state.accepts_explicit_wait()
                && let Some(request) = select_applicable_request(turn, &input.pending_requests)
            {
                let (waiting_state, attention_kind, action_kind, default_reason) =
                    pending_request_classification(effective_request_kind(request));
                let detail = human_reason(request.reason.as_deref());
                let assessment_reason = detail.clone().unwrap_or_else(|| default_reason.to_owned());
                let attention_reason = match detail {
                    Some(detail) if !detail.eq_ignore_ascii_case(default_reason) => {
                        format!("{}: {detail}", waiting_state.label())
                    }
                    _ => default_reason.to_owned(),
                };
                attention.push(LifecycleAttention {
                    kind: attention_kind,
                    reason: attention_reason,
                    next_action: action_kind.action(),
                });
                (
                    waiting_state,
                    assessment_reason,
                    current_turn_id.or_else(|| request.turn_id.clone()),
                    recorded_state,
                )
            } else {
                let reason = turn_reason(turn, base_state);
                if let Some((kind, action_kind)) = primary_state_attention(base_state) {
                    attention.push(LifecycleAttention {
                        kind,
                        reason: primary_attention_reason(&reason, base_state),
                        next_action: action_kind.action(),
                    });
                }
                (base_state, reason, current_turn_id, recorded_state)
            }
        } else if let Some(request) = select_unscoped_request(&input.pending_requests) {
            let (waiting_state, attention_kind, action_kind, default_reason) =
                pending_request_classification(effective_request_kind(request));
            let detail = human_reason(request.reason.as_deref());
            let reason = detail.clone().unwrap_or_else(|| default_reason.to_owned());
            let attention_reason = match detail {
                Some(detail) if !detail.eq_ignore_ascii_case(default_reason) => {
                    format!("{}: {detail}", waiting_state.label())
                }
                _ => default_reason.to_owned(),
            };
            attention.push(LifecycleAttention {
                kind: attention_kind,
                reason: attention_reason,
                next_action: action_kind.action(),
            });
            (waiting_state, reason, request.turn_id.clone(), None)
        } else {
            (
                LifecycleState::Unconfirmed,
                "Not enough recorded lifecycle evidence".to_owned(),
                None,
                None,
            )
        };

    append_worker_attention(
        &mut attention,
        selected_turn.as_ref(),
        &input.worker_failures,
        input.worker_failures_truncated,
    );
    if let StallStatus::Stalled {
        reason,
        next_action,
    } = &stall
    {
        attention.push(LifecycleAttention {
            kind: AttentionKind::Stalled,
            reason: reason.clone(),
            next_action: *next_action,
        });
    }

    LifecycleAssessment {
        state,
        reason,
        current_turn_id,
        recorded_state,
        attention,
        stall,
        collection,
    }
}

/// Assess one recorded session row. No provider branch or ambient state is
/// consulted. Caller-supplied collection signals can add explicit collector
/// delayed/backlog facts while session completeness flags stay honest.
pub fn assess_session(session: &RecordedSession) -> LifecycleAssessment {
    assess_session_with_collection(session, CollectionSignals::default())
}

pub fn assess_session_with_collection(
    session: &RecordedSession,
    mut collection: CollectionSignals,
) -> LifecycleAssessment {
    collection.request_status_unknown |= !session.pending_status_known;
    collection.collection_truncated |= session.worker_failures_truncated;
    let input = input_from_session(session, collection);
    assess_lifecycle(&input)
}

fn assess_collection(signals: CollectionSignals) -> CollectionStatus {
    let (condition, detail) = if signals.collector_delayed {
        (
            CollectionCondition::Delayed,
            "Collector delayed · later collection results are not in this snapshot".to_owned(),
        )
    } else if signals.collector_backlog {
        (
            CollectionCondition::Backlog,
            "Collector backlog · queued collection has not reached this snapshot".to_owned(),
        )
    } else if signals.source_error {
        (
            CollectionCondition::Limited,
            "Source read incomplete · saved history remains readable".to_owned(),
        )
    } else if signals.page_truncated
        || signals.collection_truncated
        || signals.request_status_unknown
    {
        (
            CollectionCondition::Limited,
            "Collection limited · loaded saved page may be incomplete".to_owned(),
        )
    } else {
        (
            CollectionCondition::Current,
            "Loaded saved page is current for this bounded snapshot".to_owned(),
        )
    };
    CollectionStatus {
        condition,
        detail,
        next_action: condition.next_action(),
    }
}

fn assess_stall(evidence: Option<&str>) -> StallStatus {
    match evidence.map(str::trim).filter(|reason| !reason.is_empty()) {
        Some(reason) => StallStatus::Stalled {
            reason: reason.to_owned(),
            next_action: SuggestedActionKind::InspectStall.action(),
        },
        None => StallStatus::NotStalled,
    }
}

fn select_current_turn(turns: &[TurnEvidence]) -> Option<GroupedTurn> {
    let mut grouped: Vec<GroupedTurn> = Vec::new();
    for evidence in turns {
        let first = evidence
            .first_observed_at_unix_ns
            .unwrap_or(evidence.observed_at_unix_ns);
        if let Some(existing) = grouped
            .iter_mut()
            .find(|turn| turn.turn_id == evidence.turn_id && turn.worker_id == evidence.worker_id)
        {
            existing.first_observed_at_unix_ns = existing.first_observed_at_unix_ns.min(first);
            if evidence.observed_at_unix_ns >= existing.observed_at_unix_ns {
                existing.state = evidence.state;
                existing.recorded_state = evidence.recorded_state.clone();
                existing.reason = evidence.reason.clone();
                existing.observed_at_unix_ns = evidence.observed_at_unix_ns;
            }
        } else {
            grouped.push(GroupedTurn {
                turn_id: evidence.turn_id.clone(),
                worker_id: evidence.worker_id.clone(),
                state: evidence.state,
                recorded_state: evidence.recorded_state.clone(),
                reason: evidence.reason.clone(),
                first_observed_at_unix_ns: first,
                observed_at_unix_ns: evidence.observed_at_unix_ns,
            });
        }
    }
    grouped
        .into_iter()
        .max_by(|left, right| left.recency_key().cmp(&right.recency_key()))
}

fn select_applicable_request<'a>(
    turn: &GroupedTurn,
    requests: &'a [PendingRequestEvidence],
) -> Option<&'a PendingRequestEvidence> {
    requests
        .iter()
        .filter(|request| request_applies_to_turn(request, turn))
        .max_by(|left, right| request_order(left).cmp(&request_order(right)))
}

fn select_unscoped_request(requests: &[PendingRequestEvidence]) -> Option<&PendingRequestEvidence> {
    requests
        .iter()
        .max_by(|left, right| request_order(left).cmp(&request_order(right)))
}

fn request_applies_to_turn(request: &PendingRequestEvidence, turn: &GroupedTurn) -> bool {
    match (turn.worker_id.as_deref(), request.worker_id.as_deref()) {
        (Some(current), Some(request_worker)) if current != request_worker => return false,
        (Some(_), None) => {}
        (None, Some(_)) => return false,
        _ => {}
    }
    match (turn.turn_id.as_deref(), request.turn_id.as_deref()) {
        (Some(current), Some(request_turn)) => request_turn == current,
        (Some(_), None) => true,
        (None, _) => true,
    }
}

fn request_order(request: &PendingRequestEvidence) -> (u64, Option<&str>, u8, Option<&str>) {
    let kind_rank = match effective_request_kind(request) {
        Some(NativeRequestKind::Approval) => 2,
        Some(NativeRequestKind::UserInput) => 1,
        None => 0,
    };
    (
        request.observed_at_unix_ns,
        request.event_id.as_deref(),
        kind_rank,
        request.turn_id.as_deref(),
    )
}

/// Typed request kind wins. Legacy generic reason aliases are normalized only
/// by neutral vocabulary shape (suffix), never by provider name.
fn effective_request_kind(request: &PendingRequestEvidence) -> Option<NativeRequestKind> {
    if request.kind.is_some() {
        return request.kind;
    }
    let reason = request.reason.as_deref()?.trim().to_ascii_lowercase();
    if reason == "approval" || reason.ends_with("_approval_request") {
        Some(NativeRequestKind::Approval)
    } else if matches!(reason.as_str(), "input" | "user_input")
        || reason.ends_with("_user_input_request")
        || reason.ends_with("_interaction_pending")
    {
        Some(NativeRequestKind::UserInput)
    } else {
        None
    }
}

fn pending_request_classification(
    kind: Option<NativeRequestKind>,
) -> (
    LifecycleState,
    AttentionKind,
    SuggestedActionKind,
    &'static str,
) {
    match kind {
        Some(NativeRequestKind::Approval) => (
            LifecycleState::WaitingForApproval,
            AttentionKind::WaitingForApproval,
            SuggestedActionKind::ApproveOrDeny,
            "Waiting for approval",
        ),
        Some(NativeRequestKind::UserInput) => (
            LifecycleState::WaitingForInput,
            AttentionKind::WaitingForInput,
            SuggestedActionKind::AnswerInput,
            "Waiting for input",
        ),
        None => (
            LifecycleState::WaitingForResponse,
            AttentionKind::WaitingForResponse,
            SuggestedActionKind::RespondToRequest,
            "Waiting for a response",
        ),
    }
}

/// Opaque machine reason codes from provider adapters (for example
/// `opencode_idle_failed`) are not human explanations and must not surface as
/// the only reason in the cockpit. This is a shape check, not a provider-name
/// branch.
fn opaque_reason_code(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.split_whitespace().count() > 1 {
        return false;
    }
    let shaped = text.chars().all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '_' | '.' | ':' | '-' | '/')
    });
    shaped && (text.contains('_') || text.contains('.') || text.len() >= 24)
}

fn human_reason(reason: Option<&str>) -> Option<String> {
    reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty() && !opaque_reason_code(reason))
        .map(str::to_owned)
}

/// Turn an opaque provider reason code into a bounded plain-language phrase by
/// dropping only the leading namespace token (`codex_network_error` ->
/// `Network error`). Lifecycle-only codes such as `opencode_idle_failed` carry
/// no additional cause and stay hidden. This is shape-based, not a provider
/// branch.
fn humanize_opaque_reason(text: &str) -> Option<String> {
    let text = text.trim();
    if !opaque_reason_code(text) {
        return None;
    }
    if let Some(failure) = agenturm_kernel::provider_failure::ProviderHttpFailure::from_reason(text)
    {
        return Some(match failure.reported_delay() {
            Some(delay) => format!("{failure} · {delay}"),
            None => failure.to_string(),
        });
    }
    let parts = text.split('_').filter(|part| !part.is_empty()).count();
    let rest = if parts >= 3 {
        text.split_once('_').map(|(_, rest)| rest)?
    } else {
        text
    };
    if rest.is_empty()
        || rest.starts_with("idle_")
        || rest.ends_with("_idle")
        || matches!(
            rest,
            "outcome_unknown" | "succeeded" | "requested" | "pending" | "completed"
        )
    {
        return None;
    }
    let words: Vec<String> = rest
        .split(['_', '-', '.', ':'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

fn turn_reason(turn: &GroupedTurn, state: LifecycleState) -> String {
    if let Some(reason) = human_reason(turn.reason.as_deref()) {
        return reason;
    }
    if let Some(reason) = turn.reason.as_deref().and_then(humanize_opaque_reason) {
        return reason;
    }
    match state {
        LifecycleState::Working => "Turn is running".to_owned(),
        LifecycleState::WaitingForResponse => "Run recorded as waiting".to_owned(),
        LifecycleState::Completed => "Latest applicable turn completed".to_owned(),
        LifecycleState::Failed => "Turn failed".to_owned(),
        LifecycleState::Interrupted => "Turn interrupted".to_owned(),
        LifecycleState::Paused => "Turn is paused".to_owned(),
        LifecycleState::Blocked => "Run is blocked".to_owned(),
        LifecycleState::Cancelled => "Run was cancelled".to_owned(),
        LifecycleState::Inactive => "Run is inactive".to_owned(),
        LifecycleState::Unconfirmed => {
            if turn.state == RecordedRunState::Unknown {
                "Recorded lifecycle state is not recognized".to_owned()
            } else {
                "Not enough recorded lifecycle evidence".to_owned()
            }
        }
        LifecycleState::WaitingForInput | LifecycleState::WaitingForApproval => {
            "Waiting for a response".to_owned()
        }
    }
}

fn primary_state_attention(state: LifecycleState) -> Option<(AttentionKind, SuggestedActionKind)> {
    match state {
        LifecycleState::WaitingForApproval => Some((
            AttentionKind::WaitingForApproval,
            SuggestedActionKind::ApproveOrDeny,
        )),
        LifecycleState::WaitingForInput => Some((
            AttentionKind::WaitingForInput,
            SuggestedActionKind::AnswerInput,
        )),
        LifecycleState::WaitingForResponse => Some((
            AttentionKind::WaitingForResponse,
            SuggestedActionKind::RespondToRequest,
        )),
        LifecycleState::Failed => Some((
            AttentionKind::Failed,
            SuggestedActionKind::InspectFailedTurn,
        )),
        LifecycleState::Interrupted => Some((
            AttentionKind::Interrupted,
            SuggestedActionKind::InspectInterruptedTurn,
        )),
        LifecycleState::Blocked => Some((
            AttentionKind::Blocked,
            SuggestedActionKind::InspectBlockedTurn,
        )),
        LifecycleState::Working
        | LifecycleState::Completed
        | LifecycleState::Paused
        | LifecycleState::Cancelled
        | LifecycleState::Inactive
        | LifecycleState::Unconfirmed => None,
    }
}

fn primary_attention_reason(reason: &str, state: LifecycleState) -> String {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return state.label().to_owned();
    }
    let label = state.label();
    if trimmed.eq_ignore_ascii_case(label)
        || trimmed.starts_with(label)
        || matches!(
            (state, trimmed),
            (LifecycleState::Failed, "Turn failed")
                | (LifecycleState::Interrupted, "Turn interrupted")
                | (LifecycleState::Blocked, "Run is blocked")
        )
    {
        trimmed.to_owned()
    } else if state.needs_attention() {
        format!("{label}: {trimmed}")
    } else {
        trimmed.to_owned()
    }
}

fn append_worker_attention(
    attention: &mut Vec<LifecycleAttention>,
    selected_turn: Option<&GroupedTurn>,
    workers: &[WorkerFailureEvidence],
    truncated: bool,
) {
    let mut seen = BTreeSet::new();
    for worker in workers {
        if !worker.state.is_failure() {
            continue;
        }
        if let Some(turn) = selected_turn
            && turn.worker_id.as_deref() == Some(worker.worker_id.as_str())
            && turn.turn_id == worker.turn_id
            && turn.state.is_failure()
        {
            // The current turn's own failure is already the primary item.
            continue;
        }
        if !seen.insert((
            worker.worker_id.clone(),
            worker.turn_id.clone(),
            worker.state,
        )) {
            continue;
        }
        let label = if worker.state == RecordedRunState::Interrupted {
            "interrupted"
        } else {
            "failed"
        };
        let detail = human_reason(worker.reason.as_deref())
            .or_else(|| worker.reason.as_deref().and_then(humanize_opaque_reason));
        let reason = match detail {
            Some(detail) => format!("Delegated worker {label}: {detail}"),
            None => format!("Delegated worker {label}"),
        };
        let kind = if worker.state == RecordedRunState::Interrupted {
            AttentionKind::WorkerInterrupted
        } else {
            AttentionKind::WorkerFailed
        };
        attention.push(LifecycleAttention {
            kind,
            reason,
            next_action: SuggestedActionKind::InspectWorkerFailure.action(),
        });
    }
    if truncated {
        attention.push(LifecycleAttention {
            kind: AttentionKind::WorkerOutcomesTruncated,
            reason: "Additional worker outcomes were not retained".to_owned(),
            next_action: SuggestedActionKind::OpenActivity.action(),
        });
    }
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn input_from_session(session: &RecordedSession, collection: CollectionSignals) -> LifecycleInput {
    let mut input = LifecycleInput {
        collection,
        worker_failures_truncated: session.worker_failures_truncated,
        ..LifecycleInput::default()
    };
    let session_worker = clean_optional(session.worker_id.as_deref());
    let session_turn = clean_optional(session.turn_id.as_deref());
    let working_at = session
        .home_evidence
        .working_at_unix_ns
        .filter(|at| *at > 0);

    if let Some(raw_state) = session.state.as_deref() {
        let state = RecordedRunState::parse(raw_state);
        input.turns.push(TurnEvidence {
            turn_id: session_turn.clone(),
            worker_id: session_worker.clone(),
            state,
            recorded_state: raw_state.trim().to_owned(),
            reason: clean_optional(session.reason.as_deref()),
            first_observed_at_unix_ns: working_at
                .or_else(|| (session.updated_at_unix_ns > 0).then_some(session.updated_at_unix_ns)),
            observed_at_unix_ns: session.updated_at_unix_ns,
        });
    } else if let Some(at) = working_at {
        input.turns.push(TurnEvidence {
            turn_id: session_turn.clone(),
            worker_id: session_worker.clone(),
            state: RecordedRunState::Running,
            recorded_state: "running".to_owned(),
            reason: Some("Recorded activity in an active turn".to_owned()),
            first_observed_at_unix_ns: Some(at),
            observed_at_unix_ns: at,
        });
    }

    if let Some(review) = session.home_evidence.review.as_deref()
        && let Some((raw_state, reason)) = review.turn.lifecycle.as_ref()
    {
        let state = RecordedRunState::parse(raw_state);
        let review_turn = clean_optional(Some(review.turn.turn_id.as_str()));
        let review_worker = clean_optional(review.turn.worker_id.as_deref());
        let same_worker = review_worker == session_worker;
        let same_turn =
            session_turn.is_none() || review_turn.is_none() || session_turn == review_turn;
        let review_at = review
            .turn
            .observed_at_unix_ns
            .max(review.changed_at_unix_ns);
        let newer_active_review = same_worker
            && state == RecordedRunState::Running
            && review_at >= session.updated_at_unix_ns;
        let review_is_current =
            same_worker && (session.state.is_none() || same_turn || newer_active_review);
        if review_is_current {
            input.turns.push(TurnEvidence {
                turn_id: review_turn.clone(),
                worker_id: review_worker.clone(),
                state,
                recorded_state: raw_state.trim().to_owned(),
                reason: clean_optional(reason.as_deref()),
                first_observed_at_unix_ns: Some(review_at),
                observed_at_unix_ns: review_at,
            });
        }
        if !same_worker
            && state.is_failure()
            && let Some(worker_id) = review_worker
        {
            input.worker_failures.push(WorkerFailureEvidence {
                worker_id,
                turn_id: review_turn,
                state,
                reason: clean_optional(reason.as_deref()),
            });
        }
    }

    for WorkerOutcome {
        worker_id,
        turn_id,
        state,
        reason,
    } in session.worker_failures.iter()
    {
        let parsed = RecordedRunState::parse(state);
        let failure = WorkerFailureEvidence {
            worker_id: worker_id.clone(),
            turn_id: clean_optional(turn_id.as_deref()),
            state: parsed,
            reason: clean_optional(reason.as_deref()),
        };
        if session.state.is_none()
            && session_worker.as_deref() == Some(worker_id.as_str())
            && parsed.is_failure()
        {
            input.turns.push(TurnEvidence {
                turn_id: failure.turn_id.clone(),
                worker_id: Some(worker_id.clone()),
                state: parsed,
                recorded_state: state.trim().to_owned(),
                reason: failure.reason.clone(),
                first_observed_at_unix_ns: (session.updated_at_unix_ns > 0)
                    .then_some(session.updated_at_unix_ns),
                observed_at_unix_ns: session.updated_at_unix_ns,
            });
        }
        input.worker_failures.push(failure);
    }

    for request in &session.pending_requests {
        if let Some(evidence) = request_for_session(request, session, session_worker.as_deref()) {
            input.pending_requests.push(evidence);
        }
    }

    input
}

fn request_for_session(
    request: &RequestEntry,
    session: &RecordedSession,
    session_worker: Option<&str>,
) -> Option<PendingRequestEvidence> {
    if request.owner.source != session.harness_id || request.owner.session != session.session_id {
        return None;
    }
    if clean_optional(request.owner.worker.as_deref()).as_deref() != session_worker {
        return None;
    }
    Some(PendingRequestEvidence {
        turn_id: clean_optional(request.owner.turn.as_deref()),
        worker_id: clean_optional(request.owner.worker.as_deref()),
        kind: request.kind,
        reason: clean_optional(Some(request.reason.as_str())),
        seen: request.seen,
        event_id: clean_optional(Some(request.event_id.as_str())),
        observed_at_unix_ns: request.timestamp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeEvidence, HomeReview, RecordedTurn, RequestProof, ReviewVersion, WorkAnchor};
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::{ExtensionId, Observation, ObservationIdentity, ObservationKind};

    const SOURCE: &str = "harness.synthetic-lifecycle";
    const SESSION: &str = "lifecycle-session";

    fn session(state: Option<&str>, turn_id: Option<&str>) -> RecordedSession {
        RecordedSession {
            harness_id: SOURCE.into(),
            provider_display_name: Some("Synthetic".into()),
            session_id: SESSION.into(),
            worker_id: None,
            task_title: Some("Synthetic lifecycle task".into()),
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 10,
            snapshot_id: ReadSnapshot::from(1),
            state: state.map(str::to_owned),
            reason: None,
            turn_id: turn_id.map(str::to_owned),
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn request(
        kind: Option<NativeRequestKind>,
        turn_id: Option<&str>,
        at: u64,
        reason: &str,
    ) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: SOURCE.into(),
                session: SESSION.into(),
                worker: None,
                turn: turn_id.map(str::to_owned),
            },
            event_id: format!("request-{at}"),
            revision: 0,
            timestamp: at,
            reason: reason.into(),
            kind,
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: ReadSnapshot::from(1),
                history_identity: None,
            },
        }
    }

    fn review_session(
        session: &mut RecordedSession,
        state: &str,
        turn_id: &str,
        worker_id: Option<&str>,
        observed_at: u64,
    ) {
        session.home_evidence.review = Some(Box::new(HomeReview {
            turn: RecordedTurn {
                harness_id: SOURCE.into(),
                session_id: SESSION.into(),
                turn_id: turn_id.into(),
                worker_id: worker_id.map(str::to_owned),
                snapshot_id: ReadSnapshot::from(1),
                observed_at_unix_ns: observed_at,
                lifecycle: Some((state.into(), None)),
            },
            changed_at_unix_ns: observed_at,
            summary: Some("Synthetic review".into()),
        }));
    }

    fn turn(
        turn_id: &str,
        state: RecordedRunState,
        first_observed: u64,
        observed_at: u64,
    ) -> TurnEvidence {
        TurnEvidence::new(state, observed_at)
            .with_turn_id(turn_id)
            .with_first_observed_at(first_observed)
    }

    #[test]
    fn newer_started_turn_overrides_older_failed_and_interrupted_turns() {
        let failed = assess_lifecycle(&LifecycleInput {
            turns: vec![
                turn("turn-1", RecordedRunState::Failed, 10, 20),
                turn("turn-2", RecordedRunState::Running, 30, 30),
            ],
            ..LifecycleInput::default()
        });
        assert_eq!(failed.state, LifecycleState::Working);
        assert_eq!(failed.current_turn_id.as_deref(), Some("turn-2"));
        assert!(failed.attention.is_empty());

        // A late interruption on the older turn still cannot replace the newer
        // turn: turn recency is anchored on when each turn began.
        let late_old_interruption = assess_lifecycle(&LifecycleInput {
            turns: vec![
                turn("turn-1", RecordedRunState::Interrupted, 10, 100),
                turn("turn-2", RecordedRunState::Running, 30, 40),
            ],
            ..LifecycleInput::default()
        });
        assert_eq!(late_old_interruption.state, LifecycleState::Working);
        assert_eq!(
            late_old_interruption.current_turn_id.as_deref(),
            Some("turn-2")
        );
        assert!(late_old_interruption.attention.is_empty());
    }

    #[test]
    fn same_turn_running_after_old_interruption_is_working() {
        let assessment = assess_lifecycle(&LifecycleInput {
            turns: vec![
                turn("turn-1", RecordedRunState::Interrupted, 10, 10),
                turn("turn-1", RecordedRunState::Running, 10, 20),
            ],
            ..LifecycleInput::default()
        });
        assert_eq!(assessment.state, LifecycleState::Working);
        assert_eq!(assessment.current_turn_id.as_deref(), Some("turn-1"));
        assert!(assessment.attention.is_empty());
    }

    #[test]
    fn old_review_failure_does_not_override_newer_running_session_turn() {
        let mut row = session(Some("running"), Some("turn-2"));
        row.updated_at_unix_ns = 50;
        review_session(&mut row, "interrupted", "turn-1", None, 100);
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Working);
        assert_eq!(assessment.current_turn_id.as_deref(), Some("turn-2"));
        assert!(
            assessment.attention.is_empty(),
            "superseded older turn must not stay current attention: {:?}",
            assessment.attention
        );
    }

    #[test]
    fn newer_terminal_review_for_same_turn_overrides_stale_running_row() {
        let mut row = session(Some("running"), Some("turn-1"));
        row.updated_at_unix_ns = 10;
        review_session(&mut row, "failed", "turn-1", None, 20);
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Failed);
        assert_eq!(assessment.current_turn_id.as_deref(), Some("turn-1"));
        let item = assessment.primary_attention().expect("failed attention");
        assert_eq!(item.kind, AttentionKind::Failed);
        assert!(!item.reason.is_empty());
        assert_eq!(
            item.next_action.kind,
            SuggestedActionKind::InspectFailedTurn
        );
    }

    #[test]
    fn same_timestamp_terminal_review_still_overrides_stale_running_row() {
        let mut row = session(Some("running"), Some("turn-1"));
        row.updated_at_unix_ns = 10;
        review_session(&mut row, "interrupted", "turn-1", None, 10);
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Interrupted);
        assert_eq!(
            assessment.primary_attention().unwrap().kind,
            AttentionKind::Interrupted
        );
    }

    #[test]
    fn paused_with_explicit_approval_is_a_waiting_approval() {
        let mut row = session(Some("paused"), Some("turn-1"));
        row.pending_requests.push(request(
            Some(NativeRequestKind::Approval),
            Some("turn-1"),
            20,
            "Synthetic approval",
        ));
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::WaitingForApproval);
        assert_eq!(assessment.label(), "Waiting for approval");
        assert_eq!(
            assessment.primary_attention().unwrap().kind,
            AttentionKind::WaitingForApproval
        );
    }

    #[test]
    fn recorded_completed_turn_is_completed_not_waiting() {
        let mut row = session(Some("completed"), Some("turn-1"));
        row.pending_requests.push(request(
            Some(NativeRequestKind::Approval),
            Some("turn-1"),
            50,
            "Old approval remains listed",
        ));
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Completed);
        assert!(!assessment.needs_attention());
        assert!(assessment.attention.is_empty());
        assert!(assessment.next_action().is_none());

        let pure = assess_lifecycle(&LifecycleInput {
            turns: vec![turn("turn-1", RecordedRunState::Completed, 10, 20)],
            pending_requests: vec![
                PendingRequestEvidence::new(Some(NativeRequestKind::UserInput), 50)
                    .with_turn_id("turn-1")
                    .with_reason("Old question"),
            ],
            ..LifecycleInput::default()
        });
        assert_eq!(pure.state, LifecycleState::Completed);
        assert!(pure.attention.is_empty());
    }

    #[test]
    fn explicit_approval_and_input_waits_stay_distinct() {
        let mut approval = session(Some("running"), Some("turn-1"));
        approval.pending_requests.push(request(
            Some(NativeRequestKind::Approval),
            Some("turn-1"),
            20,
            "Waiting for deployment permission",
        ));
        let approval = assess_session(&approval);
        assert_eq!(approval.state, LifecycleState::WaitingForApproval);
        assert_eq!(approval.label(), "Waiting for approval");
        let item = approval.primary_attention().expect("approval attention");
        assert_eq!(item.kind, AttentionKind::WaitingForApproval);
        assert!(item.reason.contains("Waiting for deployment permission"));
        assert_eq!(item.next_action.kind, SuggestedActionKind::ApproveOrDeny);

        let mut input = session(Some("running"), Some("turn-1"));
        input.pending_requests.push(request(
            Some(NativeRequestKind::UserInput),
            Some("turn-1"),
            20,
            "Choose the rollout target",
        ));
        let input = assess_session(&input);
        assert_eq!(input.state, LifecycleState::WaitingForInput);
        assert_eq!(input.label(), "Waiting for input");
        let item = input.primary_attention().expect("input attention");
        assert_eq!(item.kind, AttentionKind::WaitingForInput);
        assert!(item.reason.contains("Choose the rollout target"));
        assert_eq!(item.next_action.kind, SuggestedActionKind::AnswerInput);
        assert_ne!(approval.state, input.state);
        assert_ne!(
            approval.primary_attention().unwrap().next_action.kind,
            input.primary_attention().unwrap().next_action.kind
        );

        let unknown_kind = assess_lifecycle(&LifecycleInput {
            turns: vec![turn("turn-1", RecordedRunState::Running, 10, 10)],
            pending_requests: vec![
                PendingRequestEvidence::new(None, 20)
                    .with_turn_id("turn-1")
                    .with_reason("Recorded question"),
            ],
            ..LifecycleInput::default()
        });
        assert_eq!(unknown_kind.state, LifecycleState::WaitingForResponse);
        assert_eq!(
            unknown_kind.primary_attention().unwrap().next_action.kind,
            SuggestedActionKind::RespondToRequest
        );

        // Untyped legacy request reasons still distinguish generic approval
        // and input shapes without provider-name branches.
        let mut legacy_approval = session(Some("running"), Some("turn-1"));
        legacy_approval.pending_requests.push(request(
            None,
            Some("turn-1"),
            20,
            "synthetic_approval_request",
        ));
        assert_eq!(
            assess_session(&legacy_approval).state,
            LifecycleState::WaitingForApproval
        );
        let mut legacy_input = session(Some("running"), Some("turn-1"));
        legacy_input.pending_requests.push(request(
            None,
            Some("turn-1"),
            20,
            "synthetic_interaction_pending",
        ));
        assert_eq!(
            assess_session(&legacy_input).state,
            LifecycleState::WaitingForInput
        );
    }

    #[test]
    fn pending_request_from_older_turn_does_not_wait_on_newer_running_turn() {
        let mut row = session(Some("running"), Some("turn-2"));
        row.updated_at_unix_ns = 30;
        row.pending_requests.push(request(
            Some(NativeRequestKind::Approval),
            Some("turn-1"),
            40,
            "Older turn approval",
        ));
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Working);
        assert!(assessment.attention.is_empty());
    }

    #[test]
    fn quiet_work_is_working_and_never_stalled_from_silence() {
        let mut row = session(Some("running"), Some("turn-1"));
        row.updated_at_unix_ns = 1;
        row.home_evidence.working_at_unix_ns = Some(1);
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Working);
        assert_eq!(assessment.stall, StallStatus::NotStalled);
        assert!(!assessment.is_stalled());
        assert!(assessment.attention.is_empty());
        assert!(!assessment.needs_attention());

        // Even with an explicit "now" far ahead of the quiet timestamp, silence
        // alone supplies no stall evidence.
        let pure = assess_lifecycle(&LifecycleInput {
            turns: vec![turn("turn-1", RecordedRunState::Running, 1, 1)],
            ..LifecycleInput::default()
        });
        assert_eq!(pure.state, LifecycleState::Working);
        assert_eq!(pure.stall, StallStatus::NotStalled);

        // Explicit admitted stall evidence is the only way to become stalled.
        let stalled = assess_lifecycle(&LifecycleInput {
            turns: vec![turn("turn-1", RecordedRunState::Running, 10, 10)],
            evidenced_stall_reason: Some("Operation heartbeat missing after start".into()),
            ..LifecycleInput::default()
        });
        assert_eq!(stalled.state, LifecycleState::Working);
        assert!(stalled.is_stalled());
        let item = stalled
            .primary_attention()
            .expect("explicit stall attention");
        assert_eq!(item.kind, AttentionKind::Stalled);
        assert!(item.reason.contains("heartbeat missing"));
        assert_eq!(item.next_action.kind, SuggestedActionKind::InspectStall);
    }

    #[test]
    fn collector_delay_and_backlog_stay_separate_from_agent_health() {
        let mut row = session(Some("running"), Some("turn-1"));
        row.updated_at_unix_ns = 20;
        let delayed = assess_session_with_collection(
            &row,
            CollectionSignals {
                collector_delayed: true,
                ..CollectionSignals::default()
            },
        );
        assert_eq!(delayed.state, LifecycleState::Working);
        assert!(!delayed.needs_attention());
        assert!(delayed.attention.is_empty());
        assert!(!delayed.is_stalled());
        assert_eq!(delayed.collection_condition(), CollectionCondition::Delayed);
        assert_eq!(delayed.collection_condition().label(), "Collector delayed");
        assert!(!delayed.collection_condition().is_agent_health());
        assert!(delayed.collection.detail.contains("Collector delayed"));
        let action = delayed.collection.next_action.expect("collector action");
        assert_eq!(action.kind, SuggestedActionKind::ReloadCollection);

        let backlog = assess_session_with_collection(
            &row,
            CollectionSignals {
                collector_backlog: true,
                ..CollectionSignals::default()
            },
        );
        assert_eq!(backlog.state, LifecycleState::Working);
        assert!(backlog.attention.is_empty());
        assert_eq!(backlog.collection_condition(), CollectionCondition::Backlog);
        assert_ne!(
            delayed.collection_condition(),
            backlog.collection_condition()
        );
        assert!(backlog.collection.detail.contains("Collector backlog"));
        assert_eq!(
            backlog.collection.next_action.unwrap().kind,
            SuggestedActionKind::WaitForCollection
        );

        let limited = assess_session(&session(Some("completed"), Some("turn-1")));
        assert_eq!(limited.state, LifecycleState::Completed);
        assert!(limited.attention.is_empty());

        row.pending_status_known = false;
        let partial = assess_session(&row);
        assert_eq!(partial.state, LifecycleState::Working);
        assert!(partial.attention.is_empty());
        assert_eq!(partial.collection_condition(), CollectionCondition::Limited);
        assert!(partial.collection.next_action.is_some());
    }

    #[test]
    fn unconfirmed_when_evidence_is_insufficient_or_unrecognized() {
        let missing = assess_session(&session(None, None));
        assert_eq!(missing.state, LifecycleState::Unconfirmed);
        assert_eq!(missing.label(), "Unconfirmed");
        assert!(
            missing
                .reason
                .contains("Not enough recorded lifecycle evidence")
        );
        assert!(!missing.needs_attention());
        assert!(missing.attention.is_empty());

        let unrecognized = assess_session(&session(Some("unrecognized"), Some("turn-1")));
        assert_eq!(unrecognized.state, LifecycleState::Unconfirmed);
        assert!(unrecognized.reason.contains("not recognized"));
        assert_eq!(unrecognized.recorded_state.as_deref(), Some("unrecognized"));

        let empty = assess_lifecycle(&LifecycleInput::default());
        assert_eq!(empty.state, LifecycleState::Unconfirmed);
        assert!(!empty.needs_attention());
    }

    #[test]
    fn delegated_worker_failure_is_attention_without_replacing_running_state() {
        let mut row = session(Some("running"), Some("turn-2"));
        row.updated_at_unix_ns = 50;
        row.worker_failures.push(WorkerOutcome {
            worker_id: "worker-1".into(),
            turn_id: Some("worker-turn-1".into()),
            state: "interrupted".into(),
            reason: Some("Synthetic worker stop".into()),
        });
        let assessment = assess_session(&row);
        assert_eq!(assessment.state, LifecycleState::Working);
        assert_eq!(assessment.current_turn_id.as_deref(), Some("turn-2"));
        assert!(assessment.needs_attention());
        let item = assessment.primary_attention().expect("worker attention");
        assert_eq!(item.kind, AttentionKind::WorkerInterrupted);
        assert!(item.reason.contains("Delegated worker interrupted"));
        assert!(item.reason.contains("Synthetic worker stop"));
        assert_eq!(
            item.next_action.kind,
            SuggestedActionKind::InspectWorkerFailure
        );
    }

    #[test]
    fn every_attention_item_has_a_concrete_reason_and_next_action() {
        let input = LifecycleInput {
            turns: vec![
                turn("turn-1", RecordedRunState::Failed, 10, 10).with_reason("late_failure"),
            ],
            worker_failures: vec![
                WorkerFailureEvidence::new("worker-a", RecordedRunState::Failed)
                    .with_turn_id("worker-turn-a"),
                WorkerFailureEvidence::new("worker-b", RecordedRunState::Interrupted)
                    .with_turn_id("worker-turn-b")
                    .with_reason("stop requested"),
            ],
            worker_failures_truncated: true,
            evidenced_stall_reason: Some("Explicit operation stall fact".into()),
            ..LifecycleInput::default()
        };
        let assessment = assess_lifecycle(&input);
        assert_eq!(assessment.state, LifecycleState::Failed);
        assert_eq!(assessment.attention.len(), 5);
        for item in &assessment.attention {
            assert!(!item.reason.trim().is_empty(), "{item:?}");
            assert!(!item.next_action.label.trim().is_empty(), "{item:?}");
        }
        let kinds: Vec<AttentionKind> = assessment.attention.iter().map(|item| item.kind).collect();
        assert!(kinds.contains(&AttentionKind::Failed));
        assert!(kinds.contains(&AttentionKind::WorkerFailed));
        assert!(kinds.contains(&AttentionKind::WorkerInterrupted));
        assert!(kinds.contains(&AttentionKind::WorkerOutcomesTruncated));
        assert!(kinds.contains(&AttentionKind::Stalled));
    }

    #[test]
    fn kernel_turn_reduction_feeds_the_same_hierarchy() {
        let observation = |event_id: &str, turn_id: &str, at: u64, state: &str| Observation {
            harness_id: ExtensionId::parse(SOURCE).unwrap(),
            event_id: event_id.into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: agenturm_kernel::ObservationScope::Session,
                session_id: Some(SESSION.into()),
                worker_id: None,
                turn_id: Some(turn_id.into()),
                operation_id: None,
            },
            observed_at_unix_ns: at,
            kind: ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        };
        let rows = [
            observation("turn-1-start", "turn-1", 10, "running"),
            observation("turn-1-interrupt", "turn-1", 100, "interrupted"),
            observation("turn-2-start", "turn-2", 30, "running"),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let turns = agenturm_kernel::turn_lifecycle::reduce_turn_lifecycles(
            &refs,
            Some(ReadSnapshot::from(1)),
            false,
        );
        let evidence: Vec<TurnEvidence> = turns
            .iter()
            .map(TurnEvidence::from_turn_lifecycle)
            .collect();
        let assessment = assess_lifecycle(&LifecycleInput {
            turns: evidence,
            ..LifecycleInput::default()
        });
        assert_eq!(assessment.state, LifecycleState::Working);
        assert_eq!(assessment.current_turn_id.as_deref(), Some("turn-2"));
    }

    #[test]
    fn lifecycle_state_classification_is_generic_and_explicit() {
        assert_eq!(
            LifecycleState::from_recorded_state("running"),
            Some(LifecycleState::Working)
        );
        assert_eq!(
            LifecycleState::from_recorded_state("claimed"),
            Some(LifecycleState::Working)
        );
        assert_eq!(
            LifecycleState::from_recorded_state("completed"),
            Some(LifecycleState::Completed)
        );
        assert_eq!(
            LifecycleState::from_recorded_state("failed"),
            Some(LifecycleState::Failed)
        );
        assert_eq!(
            LifecycleState::from_recorded_state("interrupted"),
            Some(LifecycleState::Interrupted)
        );
        assert_eq!(LifecycleState::from_recorded_state("mystery"), None);
        assert_eq!(LifecycleState::Working.badge_label(), Some("Working"));
        assert_eq!(
            LifecycleState::WaitingForApproval.badge_label(),
            Some("Approval")
        );
        assert_eq!(LifecycleState::WaitingForInput.badge_label(), Some("Input"));
        assert_eq!(LifecycleState::Completed.badge_label(), Some("Ready"));
        assert_eq!(LifecycleState::Unconfirmed.badge_label(), None);
    }
}
