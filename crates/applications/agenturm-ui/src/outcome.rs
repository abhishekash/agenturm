//! Shared outcome contract for the Agents list, Review inspector and Activity.
//!
//! Provider-neutral by construction: callers supply admitted facts from the
//! existing summary, conversation and evidence projections. The module never
//! reads sources, bodies or ambient state and never invents progress, checks or
//! operation outcomes. Unauthorized conversation text stays out of list
//! previews; Review carries a body only when the exact authorized part is
//! already available in the supplied [`ConversationPage`].

use crate::{
    ConversationPage, ConversationPart, ConversationPartKind, ConversationPartState, HomeReview,
    RecordedSession, RequestEntry, WorkerOutcome,
};
use agenturm_kernel::ReadSnapshot;

/// Stable identity for one source/session/worker outcome.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct OutcomeIdentity {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

impl OutcomeIdentity {
    pub fn from_session(session: &RecordedSession) -> Self {
        Self {
            source_id: session.harness_id.clone(),
            session_id: session.session_id.clone(),
            worker_id: session.worker_id.clone(),
        }
    }
}

/// Primary grouping used by the Agents list and counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentCondition {
    NeedsAttention,
    Working,
    Completed,
    Other,
}

impl AgentCondition {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs attention",
            Self::Working => "Working",
            Self::Completed => "Completed",
            Self::Other => "Other",
        }
    }
}

/// Typed observed facts extracted by provider-neutral evidence projection.
/// Every string is display-safe and must not carry raw commands, outputs,
/// reasoning or arbitrary private payloads.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObservedOutcome {
    pub changes: Vec<String>,
    pub checks: Vec<String>,
    pub git: Vec<String>,
    pub failures: Vec<String>,
}

impl ObservedOutcome {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
            && self.checks.is_empty()
            && self.git.is_empty()
            && self.failures.is_empty()
    }

    /// Concise ordered display lines for Review/Activity.
    pub fn lines(&self) -> Vec<String> {
        self.changes
            .iter()
            .chain(&self.checks)
            .chain(&self.git)
            .chain(&self.failures)
            .filter(|line| !line.trim().is_empty())
            .cloned()
            .collect()
    }
}

/// One safe observed line with provenance for Review and Activity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FactKind {
    Change,
    Check,
    Git,
    Failure,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutcomeFact {
    pub kind: FactKind,
    pub text: String,
    /// True when the line came from recorded observation rather than an agent
    /// prose claim. The renderer must keep this distinction visible.
    pub observed: bool,
}

/// Next useful user action. Presentation modules map the intent to the exact
/// existing workspace destination; the contract never names provider keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionIntent {
    InspectEvidence,
    OpenActivity,
    ReadReply,
    EnableReplies,
    InspectAccess,
    MarkReviewed,
    Retry,
    OpenReview,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NextAction {
    pub label: String,
    pub key: Option<char>,
    pub intent: ActionIntent,
}

impl NextAction {
    pub fn new(label: impl Into<String>, key: Option<char>, intent: ActionIntent) -> Self {
        Self {
            label: label.into(),
            key,
            intent,
        }
    }
}

/// One row in the outcome-first Agents list. It deliberately contains no
/// conversation body so unauthorized text cannot reach list previews.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentOutcome {
    pub identity: OutcomeIdentity,
    pub title: String,
    pub condition: AgentCondition,
    pub status_label: String,
    /// Second row line: concise outcome, activity or blocker.
    pub detail: String,
    pub attention_reason: Option<String>,
    pub next_action: Option<NextAction>,
    pub parent: Option<OutcomeIdentity>,
    pub reviewed: bool,
    pub updated_at_unix_ns: u64,
    pub snapshot_id: ReadSnapshot,
    pub observed: ObservedOutcome,
}

impl AgentOutcome {
    pub fn is_attention(&self) -> bool {
        self.condition == AgentCondition::NeedsAttention
    }

    pub fn is_working(&self) -> bool {
        self.condition == AgentCondition::Working
    }

    pub fn is_completed(&self) -> bool {
        matches!(
            self.condition,
            AgentCondition::Completed | AgentCondition::Other
        )
    }
}

/// Disclosure state of one Review section. Only `Available` may carry text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DisclosureState {
    Available,
    NeedsPermission,
    Denied,
    Unavailable,
    Stale,
}

/// One conversation section supplied to Review. `text` is populated only from
/// an already authorized `ConversationPage` part with state `Available`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewText {
    pub text: Option<String>,
    pub state: DisclosureState,
    pub notice: Option<String>,
}

impl ReviewText {
    pub fn available(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            state: DisclosureState::Available,
            notice: None,
        }
    }

    pub fn with_state(state: DisclosureState, notice: Option<String>) -> Self {
        Self {
            text: None,
            state,
            notice,
        }
    }
}

/// One unresolved issue or explicit decision for Review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttentionItem {
    pub reason: String,
    pub next_action: Option<NextAction>,
}

/// Reading model for the persistent Review inspector and compact Review screen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewOutcome {
    pub identity: OutcomeIdentity,
    pub title: String,
    pub condition: AgentCondition,
    pub status_label: String,
    pub status_detail: Option<String>,
    pub request: Option<ReviewText>,
    pub follow_up: Option<ReviewText>,
    pub reply: Option<ReviewText>,
    /// Present when the source exposes an assistant permission boundary.
    pub reply_access_source: Option<String>,
    pub reply_can_enable: bool,
    pub reply_can_revoke: bool,
    pub observed_work: Vec<OutcomeFact>,
    pub needs_attention: Vec<AttentionItem>,
    pub next_action: Option<NextAction>,
    pub reviewed: bool,
    pub updated_at_unix_ns: u64,
    pub snapshot_id: ReadSnapshot,
}

impl ReviewOutcome {
    pub fn shows_enable_replies(&self) -> bool {
        self.reply
            .as_ref()
            .is_some_and(|reply| reply.state == DisclosureState::NeedsPermission)
            && self.reply_can_enable
    }
}

fn session_display_title(session: &RecordedSession) -> String {
    let title = session.display_name().trim().to_owned();
    if title.is_empty() {
        "Untitled session".into()
    } else {
        title
    }
}

fn pending_request(session: &RecordedSession) -> Option<&RequestEntry> {
    session
        .pending_requests
        .iter()
        .max_by_key(|request| request.timestamp)
}

fn pending_label(request: &RequestEntry) -> (&'static str, Option<String>) {
    let label = match request.kind {
        Some(agenturm_kernel::native_review::NativeRequestKind::Approval) => "Approval",
        Some(agenturm_kernel::native_review::NativeRequestKind::UserInput) => "Input",
        None => "Waiting",
    };
    let reason = request.reason.trim();
    let detail = if reason.is_empty() {
        None
    } else {
        Some(reason.to_owned())
    };
    (label, detail)
}

fn failed_worker(session: &RecordedSession) -> Option<&WorkerOutcome> {
    session
        .worker_failures
        .iter()
        .filter(|worker| agenturm_kernel::is_failure_outcome(&worker.state))
        .max_by(|left, right| {
            (&left.worker_id, &left.turn_id).cmp(&(&right.worker_id, &right.turn_id))
        })
}

fn state_is_active(state: Option<&str>) -> bool {
    matches!(
        state,
        Some("running" | "started" | "restored" | "working" | "active" | "in_progress")
    )
}

fn state_is_attention(state: Option<&str>) -> bool {
    matches!(state, Some("failed" | "interrupted" | "blocked" | "error"))
}

fn state_is_completed(state: Option<&str>) -> bool {
    matches!(state, Some("completed" | "ended"))
}

fn observed_from_session(session: &RecordedSession) -> ObservedOutcome {
    session
        .home_evidence
        .observed
        .as_deref()
        .cloned()
        .unwrap_or_default()
}

fn observed_facts(observed: &ObservedOutcome) -> Vec<OutcomeFact> {
    let mut facts = Vec::new();
    for text in &observed.changes {
        if !text.trim().is_empty() {
            facts.push(OutcomeFact {
                kind: FactKind::Change,
                text: text.trim().to_owned(),
                observed: true,
            });
        }
    }
    for text in &observed.checks {
        if !text.trim().is_empty() {
            facts.push(OutcomeFact {
                kind: FactKind::Check,
                text: text.trim().to_owned(),
                observed: true,
            });
        }
    }
    for text in &observed.git {
        if !text.trim().is_empty() {
            facts.push(OutcomeFact {
                kind: FactKind::Git,
                text: text.trim().to_owned(),
                observed: true,
            });
        }
    }
    for text in &observed.failures {
        if !text.trim().is_empty() {
            facts.push(OutcomeFact {
                kind: FactKind::Failure,
                text: text.trim().to_owned(),
                observed: true,
            });
        }
    }
    facts
}

fn attention_facts(session: &RecordedSession, observed: &ObservedOutcome) -> Vec<AttentionItem> {
    let mut attention = Vec::new();
    if let Some(request) = pending_request(session) {
        let (label, detail) = pending_label(request);
        let reason = match detail {
            Some(detail) => format!("{label}: {detail}"),
            None if label == "Approval" => "Waiting for approval".into(),
            None if label == "Input" => "Waiting for input".into(),
            None => "Waiting for a response".into(),
        };
        attention.push(AttentionItem {
            reason,
            next_action: Some(NextAction::new(
                "Respond in the agent terminal",
                None,
                ActionIntent::InspectAccess,
            )),
        });
    }
    if let Some(worker) = failed_worker(session) {
        let label = if worker.state == "interrupted" {
            "interrupted"
        } else {
            "failed"
        };
        let reason = worker
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map_or_else(
                || format!("Delegated worker {label}"),
                |reason| format!("Delegated worker {label}: {reason}"),
            );
        attention.push(AttentionItem {
            reason,
            next_action: Some(NextAction::new(
                "Inspect worker failure",
                Some('s'),
                ActionIntent::InspectEvidence,
            )),
        });
    }
    if let Some(reason) = session
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        if state_is_attention(session.state.as_deref()) {
            let label = match session.state.as_deref() {
                Some("failed" | "error") => "Failed",
                Some("interrupted") => "Interrupted",
                Some("blocked") => "Blocked",
                _ => "Needs attention",
            };
            attention.push(AttentionItem {
                reason: format!("{label}: {reason}"),
                next_action: Some(NextAction::new(
                    "Inspect failure evidence",
                    Some('s'),
                    ActionIntent::InspectEvidence,
                )),
            });
        }
    } else if state_is_attention(session.state.as_deref()) && attention.is_empty() {
        let (label, action) = match session.state.as_deref() {
            Some("failed" | "error") => (
                "Failed",
                NextAction::new(
                    "Inspect failure evidence",
                    Some('s'),
                    ActionIntent::InspectEvidence,
                ),
            ),
            Some("interrupted") => (
                "Interrupted",
                NextAction::new(
                    "Inspect interrupted work",
                    Some('s'),
                    ActionIntent::OpenActivity,
                ),
            ),
            _ => (
                "Blocked",
                NextAction::new(
                    "Inspect blocked work",
                    Some('s'),
                    ActionIntent::OpenActivity,
                ),
            ),
        };
        attention.push(AttentionItem {
            reason: label.into(),
            next_action: Some(action),
        });
    }
    for failure in &observed.failures {
        let failure = failure.trim();
        if failure.is_empty() {
            continue;
        }
        if !attention.iter().any(|item| {
            item.reason
                .to_ascii_lowercase()
                .contains(&failure.to_ascii_lowercase())
        }) {
            attention.push(AttentionItem {
                reason: failure.to_owned(),
                next_action: Some(NextAction::new(
                    "Inspect failed evidence",
                    Some('s'),
                    ActionIntent::InspectEvidence,
                )),
            });
        }
    }
    if session.worker_failures_truncated {
        attention.push(AttentionItem {
            reason: "Additional worker outcomes were not retained".into(),
            next_action: Some(NextAction::new(
                "Open Activity",
                Some('s'),
                ActionIntent::OpenActivity,
            )),
        });
    }
    attention
}

fn status_and_condition(
    session: &RecordedSession,
    observed: &ObservedOutcome,
    attention: &[AttentionItem],
) -> (AgentCondition, &'static str, Option<String>) {
    if let Some(request) = pending_request(session) {
        let (label, detail) = pending_label(request);
        return (
            AgentCondition::NeedsAttention,
            label,
            detail.or_else(|| Some(format!("Waiting for {label}"))),
        );
    }
    if !attention.is_empty()
        && (state_is_attention(session.state.as_deref())
            || !session.worker_failures.is_empty()
            || !observed.failures.is_empty())
    {
        let label = match session.state.as_deref() {
            Some("failed" | "error") => "Failed",
            Some("interrupted") => "Interrupted",
            Some("blocked") => "Blocked",
            _ if !session.worker_failures.is_empty()
                && state_is_active(session.state.as_deref()) =>
            {
                "Worker failed"
            }
            _ if !observed.failures.is_empty() => "Failed",
            _ => "Needs attention",
        };
        return (
            AgentCondition::NeedsAttention,
            label,
            attention.first().map(|item| item.reason.clone()),
        );
    }
    if state_is_active(session.state.as_deref()) {
        let detail = session
            .native_context
            .as_deref()
            .and_then(|context| context.last_activity.as_deref())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .or_else(|| session.home_evidence.review.as_deref().and_then(|_| None))
            .or_else(|| observed.lines().into_iter().next())
            .unwrap_or_else(|| "Work in progress · no recent activity recorded".into());
        return (AgentCondition::Working, "Working", Some(detail));
    }
    if state_is_completed(session.state.as_deref()) {
        let detail = session
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                session
                    .home_evidence
                    .review
                    .as_deref()
                    .and_then(home_review_detail)
            })
            .or_else(|| observed.lines().into_iter().next())
            .or_else(|| {
                session
                    .native_context
                    .as_deref()
                    .and_then(|context| context.last_activity.as_deref())
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            });
        return (
            AgentCondition::Completed,
            if session.reviewed {
                "Reviewed"
            } else {
                "Completed"
            },
            detail,
        );
    }
    if session.state.is_some() {
        let label = match session.state.as_deref() {
            Some("paused") => "Paused",
            Some("cancelled" | "canceled") => "Cancelled",
            Some("idle") => "Idle",
            Some("stopped") => "Stopped",
            Some("closed") => "Closed",
            _ => "Unconfirmed",
        };
        return (
            AgentCondition::Other,
            label,
            session.reason.clone().or_else(|| {
                session
                    .native_context
                    .as_deref()
                    .and_then(|context| context.last_activity.as_deref())
                    .map(str::to_owned)
            }),
        );
    }
    (
        AgentCondition::Other,
        "Unconfirmed",
        Some("Not enough recorded lifecycle evidence".into()),
    )
}

fn home_review_detail(review: &HomeReview) -> Option<String> {
    review
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Build one outcome-first Agents row from recorded metadata and observed facts.
pub fn agent_outcome(session: &RecordedSession) -> AgentOutcome {
    let observed = observed_from_session(session);
    let attention = attention_facts(session, &observed);
    let (condition, status_label, detail) = status_and_condition(session, &observed, &attention);
    let attention_reason = if condition == AgentCondition::NeedsAttention {
        attention.first().map(|item| item.reason.clone())
    } else {
        None
    };
    let next_action = attention
        .first()
        .and_then(|item| item.next_action.clone())
        .or_else(|| default_next_action(session, condition));
    let parent = session
        .parent_session_id
        .as_ref()
        .map(|parent| OutcomeIdentity {
            source_id: session.harness_id.clone(),
            session_id: parent.clone(),
            worker_id: None,
        });
    AgentOutcome {
        identity: OutcomeIdentity::from_session(session),
        title: session_display_title(session),
        condition,
        status_label: status_label.into(),
        detail: detail.unwrap_or_else(|| "No outcome recorded".into()),
        attention_reason,
        next_action,
        parent,
        reviewed: session.reviewed,
        updated_at_unix_ns: session.updated_at_unix_ns,
        snapshot_id: session.snapshot_id,
        observed,
    }
}

fn default_next_action(session: &RecordedSession, condition: AgentCondition) -> Option<NextAction> {
    match condition {
        AgentCondition::Completed => Some(NextAction::new(
            "Read agent reply",
            Some('r'),
            ActionIntent::ReadReply,
        )),
        AgentCondition::Working => Some(NextAction::new(
            "Open Activity",
            Some('s'),
            ActionIntent::OpenActivity,
        )),
        AgentCondition::NeedsAttention => Some(NextAction::new(
            "Inspect evidence",
            Some('s'),
            ActionIntent::InspectEvidence,
        )),
        AgentCondition::Other => {
            let _ = session;
            Some(NextAction::new(
                "Open Review",
                None,
                ActionIntent::OpenReview,
            ))
        }
    }
}

fn part_state(part: &ConversationPart) -> DisclosureState {
    match &part.state {
        ConversationPartState::Available => DisclosureState::Available,
        ConversationPartState::PermissionRequired(_) => DisclosureState::NeedsPermission,
        ConversationPartState::Denied(_) => DisclosureState::Denied,
        ConversationPartState::Unavailable(_) => DisclosureState::Unavailable,
        ConversationPartState::Stale(_) => DisclosureState::Stale,
    }
}

fn review_part(part: Option<&ConversationPart>) -> Option<ReviewText> {
    let part = part?;
    let state = part_state(part);
    match &part.state {
        ConversationPartState::Available => match part.excerpt.as_deref() {
            Some(text) if !text.is_empty() => Some(ReviewText {
                text: Some(text.to_owned()),
                state: DisclosureState::Available,
                notice: None,
            }),
            _ => Some(ReviewText::with_state(
                DisclosureState::Unavailable,
                Some("No verified excerpt is available".into()),
            )),
        },
        ConversationPartState::PermissionRequired(reason) => Some(ReviewText::with_state(
            DisclosureState::NeedsPermission,
            Some(reason.clone()),
        )),
        ConversationPartState::Denied(reason) => Some(ReviewText::with_state(
            DisclosureState::Denied,
            Some(reason.clone()),
        )),
        ConversationPartState::Unavailable(reason) => Some(ReviewText::with_state(
            DisclosureState::Unavailable,
            Some(reason.clone()),
        )),
        ConversationPartState::Stale(reason) => Some(ReviewText::with_state(
            DisclosureState::Stale,
            Some(reason.clone()),
        )),
    }
    .map(|mut text| {
        if text.state != state {
            text.state = state;
        }
        text
    })
}

/// Build the shared Review reading model for one exact session/worker. Any
/// conversation body comes only from the supplied authorized `ConversationPage`.
pub fn review_outcome(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
) -> ReviewOutcome {
    let agent = agent_outcome(session);
    let observed_facts = observed_facts(&agent.observed);
    let request = conversation
        .and_then(|page| page.request.as_ref())
        .filter(|part| part.kind == ConversationPartKind::Request)
        .and_then(|part| review_part(Some(part)));
    let follow_up = conversation
        .and_then(|page| page.latest_instruction.as_ref())
        .filter(|part| part.kind == ConversationPartKind::LatestInstruction)
        .and_then(|part| review_part(Some(part)));
    let reply = conversation
        .and_then(|page| page.reply.as_ref())
        .filter(|part| part.kind == ConversationPartKind::Reply)
        .and_then(|part| review_part(Some(part)))
        .or_else(|| {
            conversation
                .and_then(|page| page.pending_question.as_ref())
                .map(|_| {
                    ReviewText::with_state(
                        DisclosureState::Unavailable,
                        Some("No agent reply captured yet".into()),
                    )
                })
        });
    let (reply_access_source, reply_can_enable, reply_can_revoke, reply_state) =
        match conversation.and_then(|page| page.access.as_ref()) {
            Some(access) => (
                Some(access.source_label.clone()),
                access.can_grant,
                access.granted,
                if !access.granted {
                    Some(ReviewText::with_state(
                        DisclosureState::NeedsPermission,
                        Some("Agent reply needs separate content approval for this source".into()),
                    ))
                } else {
                    None
                },
            ),
            None => (None, false, false, None),
        };
    let reply = match (reply, reply_state) {
        (Some(text), _) => Some(text),
        (None, Some(state)) => Some(state),
        (None, None) => None,
    };
    let mut needs_attention = attention_facts(session, &agent.observed);
    if agent.condition == AgentCondition::NeedsAttention && needs_attention.is_empty() {
        needs_attention.push(AttentionItem {
            reason: agent
                .attention_reason
                .clone()
                .unwrap_or_else(|| agent.detail.clone()),
            next_action: agent.next_action.clone(),
        });
    }
    let next_action = agent.next_action.clone().or_else(|| {
        if reply.is_some() {
            Some(NextAction::new(
                "Read agent reply",
                Some('r'),
                ActionIntent::ReadReply,
            ))
        } else {
            None
        }
    });
    ReviewOutcome {
        identity: agent.identity,
        title: agent.title,
        condition: agent.condition,
        status_label: agent.status_label,
        status_detail: Some(agent.detail),
        request,
        follow_up,
        reply,
        reply_access_source,
        reply_can_enable,
        reply_can_revoke,
        observed_work: observed_facts,
        needs_attention,
        next_action,
        reviewed: session.reviewed,
        updated_at_unix_ns: session.updated_at_unix_ns,
        snapshot_id: session.snapshot_id,
    }
}

/// Order rows for the Agents screen: actionable first, then active, then
/// completed, newest recorded activity within each section, stable identity
/// as the final tie-break. Callers freeze this order while navigating.
pub fn rank_outcomes(rows: &mut [AgentOutcome]) {
    rows.sort_by(|left, right| {
        let rank = |row: &AgentOutcome| match row.condition {
            AgentCondition::NeedsAttention => 0u8,
            AgentCondition::Working => 1,
            AgentCondition::Completed => 2,
            AgentCondition::Other => 3,
        };
        rank(left)
            .cmp(&rank(right))
            .then_with(|| right.updated_at_unix_ns.cmp(&left.updated_at_unix_ns))
            .then_with(|| left.identity.cmp(&right.identity))
    });
}

/// Count sections for the Agents header. Reviewed work stays in the completed
/// count because review is a user acknowledgement, not an execution outcome.
pub fn counts(rows: &[AgentOutcome]) -> OutcomeCounts {
    let mut counts = OutcomeCounts::default();
    for row in rows {
        counts.all += 1;
        match row.condition {
            AgentCondition::NeedsAttention => counts.needs_attention += 1,
            AgentCondition::Working => counts.working += 1,
            AgentCondition::Completed | AgentCondition::Other => counts.completed += 1,
        }
    }
    counts
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OutcomeCounts {
    pub all: usize,
    pub needs_attention: usize,
    pub working: usize,
    pub completed: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeEvidence, ReviewVersion};

    fn session(state: Option<&str>, title: &str) -> RecordedSession {
        RecordedSession {
            harness_id: "harness.example".into(),
            provider_display_name: Some("Example".into()),
            session_id: "session-1".into(),
            worker_id: None,
            task_title: Some(title.into()),
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 10,
            snapshot_id: 1.into(),
            state: state.map(str::to_owned),
            reason: None,
            turn_id: None,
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

    #[test]
    fn completed_row_uses_observed_facts_without_agent_prose() {
        let mut row = session(Some("completed"), "Implement CSV export");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: vec!["4 files changed".into()],
            checks: vec!["18 tests passed".into()],
            ..Default::default()
        }));
        let outcome = agent_outcome(&row);
        assert_eq!(outcome.condition, AgentCondition::Completed);
        assert_eq!(outcome.detail, "4 files changed");
        assert_eq!(
            review_outcome(&row, None).observed_work.len(),
            2,
            "review keeps every observed fact"
        );
    }

    #[test]
    fn approval_wait_is_attention_with_reason_and_action() {
        let mut row = session(Some("running"), "Deploy staging");
        row.pending_requests.push(RequestEntry {
            owner: crate::WorkAnchor {
                source: row.harness_id.clone(),
                session: row.session_id.clone(),
                worker: None,
                turn: None,
            },
            event_id: "e".into(),
            revision: 1,
            timestamp: 5,
            reason: "Waiting for deployment permission".into(),
            kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            command: None,
            seen: false,
            proof: crate::RequestProof {
                snapshot_id: 1.into(),
                history_identity: None,
            },
        });
        let outcome = agent_outcome(&row);
        assert_eq!(outcome.condition, AgentCondition::NeedsAttention);
        assert_eq!(outcome.status_label, "Approval");
        assert!(
            outcome
                .attention_reason
                .unwrap()
                .contains("deployment permission")
        );
        assert!(outcome.next_action.is_some());
    }

    #[test]
    fn active_turn_is_working() {
        let row = session(Some("running"), "Optimize SQLite queries");
        let outcome = agent_outcome(&row);
        assert_eq!(outcome.condition, AgentCondition::Working);
        assert_eq!(outcome.status_label, "Working");
    }

    #[test]
    fn ordering_puts_actionable_before_active_and_completed() {
        let mut rows = vec![
            agent_outcome(&session(Some("completed"), "Done")),
            agent_outcome(&session(Some("running"), "Working")),
            agent_outcome(&session(Some("failed"), "Failed")),
        ];
        rank_outcomes(&mut rows);
        assert_eq!(rows[0].title, "Failed");
        assert_eq!(rows[1].title, "Working");
        assert_eq!(rows[2].title, "Done");
        let counts = counts(&rows);
        assert_eq!(
            (counts.needs_attention, counts.working, counts.completed),
            (1, 1, 1)
        );
    }

    #[test]
    fn permission_required_reply_keeps_body_hidden() {
        let row = session(Some("completed"), "Review");
        let page = ConversationPage {
            anchor: crate::WorkAnchor {
                source: row.harness_id.clone(),
                session: row.session_id.clone(),
                worker: None,
                turn: None,
            },
            snapshot_id: 1.into(),
            request_generation: 1,
            history_identity: None,
            access: Some(crate::ConversationAccess {
                source_id: row.harness_id.clone(),
                content_kind: "example.assistant_text".into(),
                source_label: "Example".into(),
                permits: "Visible answer text only".into(),
                revoke_hint: "revoke".into(),
                grant_hint: "grant".into(),
                can_grant: true,
                granted: false,
            }),
            request: None,
            latest_instruction: None,
            pending_question: None,
            reply: Some(ConversationPart {
                kind: ConversationPartKind::Reply,
                event_id: "e".into(),
                revision: 1,
                turn_id: "t".into(),
                timestamp: 1,
                finality: None,
                excerpt: Some("PRIVATE MUST NOT LEAK".into()),
                state: ConversationPartState::PermissionRequired("approval required".into()),
            }),
            reply_entry: None,
            truncated: false,
            notice: None,
        };
        let review = review_outcome(&row, Some(&page));
        assert!(review.shows_enable_replies());
        assert!(!format!("{review:?}").contains("PRIVATE MUST NOT LEAK"));
        let reply = review.reply.unwrap();
        assert_eq!(reply.state, DisclosureState::NeedsPermission);
        assert_eq!(reply.text, None);
    }
}
