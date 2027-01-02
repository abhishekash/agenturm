//! Shared outcome contract for the Agents list, Review inspector and Activity.
//!
//! Provider-neutral by construction: callers supply admitted facts from the
//! existing summary, conversation and evidence projections. The module never
//! reads sources, bodies or ambient state and never invents progress, checks or
//! operation outcomes. Unauthorized conversation text stays out of list
//! previews; Review carries a body only when the exact authorized part is
//! already available in the supplied [`ConversationPage`].
//!
//! Integration hooks stay narrow so later projections can feed this contract
//! without changing callers:
//!
//! * lifecycle state, attention and next actions come from the shared
//!   [`crate::lifecycle::assess_session_with_collection`] assessment;
//! * typed quality and action facts arrive through [`OutcomeInputs::work`]
//!   (or [`agent_outcome_with_work_summary`]);
//! * operation classification can supply an explicit [`OutcomeKind`] through
//!   [`OutcomeInputs::kind`], otherwise the classifier falls back to admitted
//!   work-summary actions/facts and neutral labels;
//! * observed outcomes are merged from `HomeEvidence.observed` and the
//!   provider-neutral [`ObservedOutcome::from_work_summary`] projection;
//! * conversation sections are mapped once by [`review_sections`] and reused
//!   by [`review_outcome`].

use crate::lifecycle::{
    CollectionSignals, LifecycleAssessment, LifecycleState, SuggestedAction, SuggestedActionKind,
    assess_session, assess_session_with_collection,
};
use crate::{
    ConversationAccess, ConversationPage, ConversationPart, ConversationPartKind,
    ConversationPartState, HomeReview, RecordedSession, ReplyEntry, RequestEntry, RequestProof,
    WorkAnchor,
};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::work_summary::{
    ActionResult, ChangeEvidence, CheckResult, OutcomeState, PendingRequestReason,
    VerificationStatus, WorkActionKind, WorkSummary,
};
use std::cmp::Ordering;

/// Stable identity for one source/session/worker outcome. The exact selected
/// turn is carried by [`AgentOutcome::turn_id`] and [`ReviewOutcome::turn_id`]
/// so this published struct keeps its existing field shape while both rows
/// still share one turn mapping.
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

    pub fn from_anchor(anchor: &WorkAnchor) -> Self {
        Self {
            source_id: anchor.source.clone(),
            session_id: anchor.session.clone(),
            worker_id: anchor.worker.clone(),
        }
    }

    /// Workspace anchor for this identity with an explicit optional turn.
    pub fn anchor_with_turn(&self, turn_id: Option<&str>) -> WorkAnchor {
        WorkAnchor {
            source: self.source_id.clone(),
            session: self.session_id.clone(),
            worker: self.worker_id.clone(),
            turn: turn_id.map(str::to_owned),
        }
    }

    pub fn anchor(&self) -> WorkAnchor {
        self.anchor_with_turn(None)
    }

    /// Whether a workspace anchor addresses this exact source/session/worker.
    pub fn matches_anchor(&self, anchor: &WorkAnchor) -> bool {
        self.source_id == anchor.source
            && self.session_id == anchor.session
            && self.worker_id == anchor.worker
    }

    /// Exact anchor comparison including an optional selected turn. A
    /// session-scoped anchor with no turn matches only when no exact turn is
    /// being pinned by the caller.
    pub fn matches_anchor_turn(&self, anchor: &WorkAnchor, turn_id: Option<&str>) -> bool {
        self.matches_anchor(anchor)
            && anchor
                .turn
                .as_deref()
                .is_none_or(|turn| turn_id == Some(turn))
    }

    pub fn matches_session(&self, session: &RecordedSession) -> bool {
        self.source_id == session.harness_id
            && self.session_id == session.session_id
            && self.worker_id == session.worker_id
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

/// Agent-list section bucket. `Other` is counted and displayed with completed
/// work so an unconfirmed or inactive row never disappears from the list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentSectionKind {
    NeedsAttention,
    Working,
    Completed,
}

impl AgentSectionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "Needs attention",
            Self::Working => "Working",
            Self::Completed => "Completed",
        }
    }

    pub fn from_condition(condition: AgentCondition) -> Self {
        match condition {
            AgentCondition::NeedsAttention => Self::NeedsAttention,
            AgentCondition::Working => Self::Working,
            AgentCondition::Completed | AgentCondition::Other => Self::Completed,
        }
    }
}

/// Typed outcome class across implementation, research, Git administration,
/// review, planning, delegation and explicit attention states. Classification
/// uses admitted typed facts and neutral operation labels only, never provider
/// names or private content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutcomeKind {
    Implementation,
    Research,
    GitAdministration,
    Review,
    Planning,
    Delegation,
    Failure,
    Approval,
    Other,
}

impl OutcomeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Implementation => "Implementation",
            Self::Research => "Research",
            Self::GitAdministration => "Git administration",
            Self::Review => "Review",
            Self::Planning => "Planning",
            Self::Delegation => "Delegation",
            Self::Failure => "Failure",
            Self::Approval => "Approval",
            Self::Other => "Other",
        }
    }

    /// Classify a bounded neutral operation label. This is the fallback hook
    /// for operation classification projections that expose a safe label but
    /// no explicit [`OutcomeKind`]. Unrecognized or private-looking labels
    /// return `None` and stay `OutcomeKind::Other`.
    pub fn from_label(label: &str) -> Option<Self> {
        let tokens: Vec<String> = label
            .split(|character: char| !character.is_ascii_alphanumeric())
            .filter(|token| !token.is_empty())
            .map(|token| token.to_ascii_lowercase())
            .collect();
        let has = |words: &[&str]| tokens.iter().any(|token| words.contains(&token.as_str()));
        if has(&[
            "delegate",
            "delegated",
            "delegation",
            "worker",
            "workers",
            "spawn",
            "spawned",
            "launch",
            "launched",
        ]) {
            return Some(Self::Delegation);
        }
        if has(&[
            "git",
            "github",
            "commit",
            "committed",
            "branch",
            "branches",
            "rebase",
            "merge",
            "merged",
            "push",
            "pushed",
            "pull",
            "tag",
            "tagged",
            "stash",
            "fetch",
            "remote",
            "checkout",
            "worktree",
        ]) {
            return Some(Self::GitAdministration);
        }
        if has(&[
            "plan",
            "planning",
            "planned",
            "design",
            "designed",
            "outline",
            "outlined",
            "proposal",
            "proposals",
            "roadmap",
            "draft",
            "drafted",
            "architecture",
        ]) {
            return Some(Self::Planning);
        }
        if has(&[
            "research",
            "researched",
            "search",
            "searched",
            "grep",
            "find",
            "found",
            "read",
            "reading",
            "explore",
            "explored",
            "lookup",
            "investigate",
            "investigated",
            "inspect",
            "inspected",
            "browse",
            "locate",
            "list",
            "glob",
            "view",
            "cat",
            "head",
            "tail",
        ]) {
            return Some(Self::Research);
        }
        if has(&[
            "review",
            "reviewed",
            "reviewing",
            "audit",
            "audited",
            "verify",
            "verified",
            "verification",
            "check",
            "checks",
            "test",
            "tests",
            "lint",
            "clippy",
            "pytest",
            "eslint",
            "mypy",
            "pyright",
            "biome",
        ]) {
            return Some(Self::Review);
        }
        if has(&[
            "implement",
            "implemented",
            "implementation",
            "edit",
            "edited",
            "edits",
            "write",
            "wrote",
            "patch",
            "patched",
            "fix",
            "fixed",
            "refactor",
            "refactored",
            "build",
            "built",
            "code",
            "coding",
            "develop",
            "developed",
            "change",
            "changed",
            "changes",
        ]) {
            return Some(Self::Implementation);
        }
        None
    }
}

/// Typed observed facts extracted by provider-neutral evidence projection.
/// Every string is display-safe and must not carry raw commands, outputs,
/// reasoning or arbitrary private payloads. Reported/attempted source claims
/// keep explicit wording such as `Reported` or `not verified` so they cannot
/// be mistaken for verified observations.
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

    /// Concise ordered display lines for Review/Activity, deduplicated across
    /// categories so a failed check recorded for attention is shown once.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for line in self
            .changes
            .iter()
            .chain(&self.checks)
            .chain(&self.git)
            .chain(&self.failures)
        {
            if let Some(line) = safe_text(line, 320)
                && !lines
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&line))
            {
                lines.push(line);
            }
        }
        lines
    }

    /// Every observed fact with provenance for Review and Activity.
    pub fn facts(&self) -> Vec<OutcomeFact> {
        let mut facts = Vec::new();
        let mut push = |kind: FactKind, lines: &[String]| {
            for line in lines {
                let Some(text) = safe_text(line, 320) else {
                    continue;
                };
                if facts
                    .iter()
                    .any(|fact: &OutcomeFact| fact.text.eq_ignore_ascii_case(&text))
                {
                    continue;
                }
                facts.push(OutcomeFact {
                    kind,
                    text,
                    observed: true,
                });
            }
        };
        push(FactKind::Change, &self.changes);
        push(FactKind::Check, &self.checks);
        push(FactKind::Git, &self.git);
        push(FactKind::Failure, &self.failures);
        facts
    }

    /// Project one provider-neutral [`WorkSummary`] into observed lines. The
    /// summary's reported changes remain labelled as reported/unverified;
    /// only checks, outcome failures and typed actions become observed facts.
    pub fn from_work_summary(summary: &WorkSummary) -> Self {
        let mut observed = Self::default();
        observed.extend_from_work_summary(summary);
        observed
    }

    /// Merge another projected observed outcome without duplicating lines.
    pub fn extend(&mut self, other: &ObservedOutcome) {
        extend_lines(&mut self.changes, &other.changes);
        extend_lines(&mut self.checks, &other.checks);
        extend_lines(&mut self.git, &other.git);
        extend_lines(&mut self.failures, &other.failures);
    }

    /// Merge typed summary facts into an existing observed outcome.
    pub fn extend_from_work_summary(&mut self, summary: &WorkSummary) {
        if let Some(changes) = summary.reported_changes.known() {
            let mut verified = 0usize;
            let mut reported_edits = 0usize;
            let mut reported_targets = 0usize;
            let mut attempted = 0usize;
            let mut unknown = 0usize;
            for record in &changes.records {
                match record.evidence {
                    ChangeEvidence::VerifiedMutation => verified += 1,
                    ChangeEvidence::ReportedEdit => reported_edits += 1,
                    ChangeEvidence::ReportedTarget => reported_targets += 1,
                    ChangeEvidence::AttemptedFileOperation => attempted += 1,
                    ChangeEvidence::Unknown => unknown += 1,
                }
            }
            if verified > 0 {
                push_line(
                    &mut self.changes,
                    if verified == 1 {
                        "Verified change recorded"
                    } else {
                        "Verified changes recorded"
                    },
                );
            }
            let mut edit_parts = Vec::new();
            if let Some(value) = changes.added.known().copied().filter(|value| *value > 0) {
                edit_parts.push(format!("+{value}"));
            }
            if let Some(value) = changes.updated.known().copied().filter(|value| *value > 0) {
                edit_parts.push(format!("~{value}"));
            }
            if let Some(value) = changes.deleted.known().copied().filter(|value| *value > 0) {
                edit_parts.push(format!("-{value}"));
            }
            if let Some(value) = changes.moved.known().copied().filter(|value| *value > 0) {
                edit_parts.push(format!("{value} moved"));
            }
            if !edit_parts.is_empty() {
                push_line(
                    &mut self.changes,
                    &format!("Reported edits: {}", edit_parts.join(" ")),
                );
            } else if reported_edits > 0 {
                push_line(&mut self.changes, "Reported file edits recorded");
            }
            let recorded_target_files: u64 = changes
                .records
                .iter()
                .filter(|record| record.evidence == ChangeEvidence::ReportedTarget)
                .filter_map(|record| record.files.known().copied())
                .sum();
            let target_count = changes
                .reported_targets
                .known()
                .copied()
                .filter(|count| *count > 0)
                .or_else(|| (recorded_target_files > 0).then_some(recorded_target_files));
            if reported_targets > 0 || target_count.is_some() {
                let line = match target_count {
                    Some(count) => format!(
                        "Reported changes to {count} file{} (not verified)",
                        if count == 1 { "" } else { "s" }
                    ),
                    None => "Reported file changes recorded (not verified)".into(),
                };
                push_line(&mut self.changes, &line);
            }
            if attempted > 0 {
                push_line(
                    &mut self.changes,
                    "File operations attempted · outcome not verified",
                );
            }
            if unknown > 0 {
                push_line(
                    &mut self.changes,
                    "Change evidence recorded without verified counts",
                );
            }
        }

        if let Some(verification) = summary.verification.known() {
            let mut latest: Vec<(String, CheckResult)> = Vec::new();
            for check in &verification.checks {
                let name = safe_text(&check.category, 64).unwrap_or_else(|| "check".into());
                if let Some(slot) = latest
                    .iter_mut()
                    .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
                {
                    slot.1 = check.result;
                } else {
                    latest.push((name, check.result));
                }
            }
            let mut saw_failed = false;
            for (name, result) in &latest {
                let line = match result {
                    CheckResult::Passed => format!("{name} passed"),
                    CheckResult::Failed => {
                        saw_failed = true;
                        format!("{name} failed")
                    }
                    CheckResult::Unknown => format!("{name} result unknown"),
                };
                push_line(&mut self.checks, &line);
                if *result == CheckResult::Failed {
                    push_line(&mut self.failures, &line);
                }
            }
            if verification.checks_truncated {
                push_line(&mut self.checks, "Additional check results not retained");
            }
            match verification.status {
                VerificationStatus::Failed if !saw_failed => {
                    push_line(&mut self.failures, "Verification failed");
                }
                VerificationStatus::Stale => {
                    push_line(&mut self.failures, "Checks are stale");
                }
                _ => {}
            }
        }

        if let Some(outcome) = summary.outcome.known() {
            match outcome.state {
                OutcomeState::Failed => push_line(&mut self.failures, "Agent failed"),
                OutcomeState::Interrupted => push_line(&mut self.failures, "Agent interrupted"),
                _ => {}
            }
        }

        if let Some(action) = summary.latest_action.known() {
            let label = safe_text(&action.label, 96);
            if action.kind == WorkActionKind::PullRequest {
                push_line(
                    &mut self.git,
                    label.as_deref().unwrap_or("Pull request opened"),
                );
            } else if matches!(
                action.kind,
                WorkActionKind::Command
                    | WorkActionKind::Mcp
                    | WorkActionKind::Tool
                    | WorkActionKind::Activity
                    | WorkActionKind::Diagnostic
            ) && let Some(label) = label.as_deref()
                && OutcomeKind::from_label(label) == Some(OutcomeKind::GitAdministration)
            {
                push_line(&mut self.git, label);
            }
            if action.kind == WorkActionKind::Verification && summary.verification.known().is_none()
            {
                let name = label.as_deref().unwrap_or("Check").to_owned();
                let line = match action.result {
                    ActionResult::Passed | ActionResult::Succeeded | ActionResult::Completed => {
                        format!("{name} passed")
                    }
                    ActionResult::Failed => format!("{name} failed"),
                    ActionResult::Interrupted => format!("{name} interrupted"),
                    ActionResult::Denied => format!("{name} denied"),
                    _ => String::new(),
                };
                if !line.is_empty() {
                    push_line(&mut self.checks, &line);
                    if action.result.is_failure() {
                        push_line(&mut self.failures, &line);
                    }
                }
            }
            if action.result.is_failure()
                && is_meaningful_action(action.kind)
                && let Some(label) = label.as_deref()
            {
                let word = match action.result {
                    ActionResult::Failed => "failed",
                    ActionResult::Interrupted => "interrupted",
                    ActionResult::Denied => "denied",
                    _ => "",
                };
                if !word.is_empty() {
                    let lower = label.to_ascii_lowercase();
                    let line = if lower.ends_with(word) {
                        label.to_owned()
                    } else {
                        format!("{label} {word}")
                    };
                    push_line(&mut self.failures, &line);
                }
            }
        }
    }
}

fn extend_lines(target: &mut Vec<String>, lines: &[String]) {
    for line in lines {
        push_line(target, line);
    }
}

fn push_line(target: &mut Vec<String>, raw: &str) {
    let Some(line) = safe_text(raw, 320) else {
        return;
    };
    if !target
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&line))
    {
        target.push(line);
    }
}

/// Preserve authority text while removing control characters and bounding
/// display length. Content bodies that are already authorized use their own
/// exact text handling and do not pass through here.
fn safe_text(raw: &str, limit: usize) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= limit {
        Some(collapsed)
    } else {
        let mut bounded: String = collapsed.chars().take(limit.saturating_sub(1)).collect();
        bounded.push('…');
        Some(bounded)
    }
}

/// One safe observed line with provenance for Review and Activity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FactKind {
    Activity,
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

impl OutcomeFact {
    pub fn observed(kind: FactKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            observed: true,
        }
    }

    /// Agent-reported prose or an unverified claim. Review/Activity must keep
    /// this visibly distinct from `observed: true` recorded facts.
    pub fn reported(kind: FactKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            observed: false,
        }
    }

    pub fn provenance_label(&self) -> &'static str {
        if self.observed {
            "Observed"
        } else {
            "Agent reported"
        }
    }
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

/// Optional integration inputs from the other provider-neutral projections.
/// Omitted inputs fall back to recorded session metadata and `HomeEvidence`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutcomeInputs<'a> {
    /// Lifecycle, verification, reported-change and latest-action facts from
    /// the shared [`WorkSummary`] contract.
    pub work: Option<&'a WorkSummary>,
    /// Explicit operation classification when available. When absent the
    /// contract classifies from typed summary actions, observed facts and
    /// safe neutral labels.
    pub kind: Option<OutcomeKind>,
}

impl<'a> OutcomeInputs<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_work(work: &'a WorkSummary) -> Self {
        Self {
            work: Some(work),
            kind: None,
        }
    }

    pub fn with_work_and_kind(work: &'a WorkSummary, kind: OutcomeKind) -> Self {
        Self {
            work: Some(work),
            kind: Some(kind),
        }
    }

    pub fn with_kind(kind: OutcomeKind) -> Self {
        Self {
            work: None,
            kind: Some(kind),
        }
    }

    pub fn work(mut self, work: &'a WorkSummary) -> Self {
        self.work = Some(work);
        self
    }

    pub fn kind(mut self, kind: OutcomeKind) -> Self {
        self.kind = Some(kind);
        self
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
    /// Additive provider-neutral outcome class for one consistent summary.
    pub kind: OutcomeKind,
    /// Additive exact recorded turn shared by the Agents row and Review.
    pub turn_id: Option<String>,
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

    /// Whether the row detail comes from an observed fact rather than a
    /// recorded reason, activity or agent-reported summary.
    pub fn detail_is_observed(&self) -> bool {
        self.observed
            .facts()
            .iter()
            .any(|fact| fact.text == self.detail)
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

/// One typed mapping of a selected [`ConversationPage`] for Review. Any body
/// comes only from an authorized part bound to the exact identity; a pending
/// question never displays an earlier reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSections {
    pub request: Option<ReviewText>,
    pub follow_up: Option<ReviewText>,
    pub pending_question: Option<ReviewText>,
    pub reply: Option<ReviewText>,
    pub access_source: Option<String>,
    pub can_enable_replies: bool,
    pub can_revoke_replies: bool,
    pub notice: Option<String>,
    pub truncated: bool,
    pub selection_matches: bool,
}

impl Default for ReviewSections {
    fn default() -> Self {
        Self {
            request: None,
            follow_up: None,
            pending_question: None,
            reply: None,
            access_source: None,
            can_enable_replies: false,
            can_revoke_replies: false,
            notice: None,
            truncated: false,
            selection_matches: true,
        }
    }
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
    /// Additive provider-neutral outcome class shared with the Agents row.
    pub kind: OutcomeKind,
    /// Additive pending-question section; never paired with an old reply.
    pub pending_question: Option<ReviewText>,
    /// Additive bounded notice from the selected conversation page.
    pub conversation_notice: Option<String>,
    /// Additive truncation flag from the selected conversation page.
    pub conversation_truncated: bool,
    /// Additive exact recorded turn shared with the Agents row.
    pub turn_id: Option<String>,
}

impl ReviewOutcome {
    pub fn shows_enable_replies(&self) -> bool {
        self.reply
            .as_ref()
            .is_some_and(|reply| reply.state == DisclosureState::NeedsPermission)
            && self.reply_can_enable
    }

    /// Whether the shared status detail comes from an observed fact rather
    /// than recorded metadata or an agent-reported summary.
    pub fn status_detail_is_observed(&self) -> bool {
        self.status_detail.as_ref().is_some_and(|detail| {
            self.observed_work
                .iter()
                .any(|fact| fact.observed && fact.text == *detail)
        })
    }
}

fn work_turn_id(work: Option<&WorkSummary>) -> Option<String> {
    let work = work?;
    work.turn_worker
        .known()
        .and_then(|turn| turn.turn_id.clone())
        .or_else(|| {
            work.scope
                .turn_worker
                .as_ref()
                .and_then(|key| key.turn_id.clone())
        })
}

fn work_lifecycle_fallback(
    work: Option<&WorkSummary>,
) -> Option<(String, Option<String>, Option<String>)> {
    let work = work?;
    if let Some(outcome) = work.outcome.known() {
        let state = match outcome.state {
            OutcomeState::Running => Some("running"),
            OutcomeState::Completed => Some("completed"),
            OutcomeState::Failed => Some("failed"),
            OutcomeState::Interrupted => Some("interrupted"),
            OutcomeState::Paused => Some("paused"),
            OutcomeState::Unknown => None,
        };
        if let Some(state) = state {
            return Some((
                state.into(),
                outcome.reason_code.clone(),
                outcome
                    .fact
                    .turn_id
                    .clone()
                    .or_else(|| work_turn_id(Some(work))),
            ));
        }
    }
    if let Some(turn) = work.turn_worker.known()
        && let Some(state) = turn.state.known()
    {
        let raw = state.state.trim();
        if !raw.is_empty() {
            return Some((
                raw.to_owned(),
                state.reason_code.clone(),
                turn.turn_id.clone().or_else(|| work_turn_id(Some(work))),
            ));
        }
    }
    if let Some(source) = work.source_session.recorded_state.known() {
        let raw = source.state.trim();
        if !raw.is_empty() {
            return Some((
                raw.to_owned(),
                source.reason_code.clone(),
                work_turn_id(Some(work)),
            ));
        }
    }
    None
}

fn work_pending_entry(session: &RecordedSession, work: &WorkSummary) -> Option<RequestEntry> {
    let pending = work.pending_request.known()?;
    let fact = &pending.fact;
    let fact_session = fact
        .session_id
        .as_deref()
        .unwrap_or(work.scope.source_session.session_id.as_str());
    if fact.source_id.as_str() != session.harness_id || fact_session != session.session_id {
        return None;
    }
    let kind = pending.kind.or(match pending.reason {
        PendingRequestReason::Approval => {
            Some(agenturm_kernel::native_review::NativeRequestKind::Approval)
        }
        PendingRequestReason::UserInput => {
            Some(agenturm_kernel::native_review::NativeRequestKind::UserInput)
        }
        PendingRequestReason::Recorded => None,
    });
    let reason = match kind {
        Some(agenturm_kernel::native_review::NativeRequestKind::Approval) => "Waiting for approval",
        Some(agenturm_kernel::native_review::NativeRequestKind::UserInput) => "Waiting for input",
        None => "Waiting for a response",
    };
    let entry = RequestEntry {
        owner: WorkAnchor {
            source: fact.source_id.as_str().to_owned(),
            session: fact_session.to_owned(),
            worker: fact.worker_id.clone().or_else(|| session.worker_id.clone()),
            turn: fact.turn_id.clone(),
        },
        event_id: fact.event_id.clone(),
        revision: fact.revision,
        timestamp: fact
            .observed_at_unix_ns
            .unwrap_or(session.updated_at_unix_ns),
        reason: reason.into(),
        kind,
        command: None,
        seen: pending.seen.unwrap_or(false),
        proof: RequestProof {
            snapshot_id: fact.snapshot_id.unwrap_or(session.snapshot_id),
            history_identity: None,
        },
    };
    let duplicate = session.pending_requests.iter().any(|request| {
        request.event_id == entry.event_id
            && request.revision == entry.revision
            && request.owner.source == entry.owner.source
            && request.owner.session == entry.owner.session
    });
    (!duplicate).then_some(entry)
}

fn lifecycle_assessment(
    session: &RecordedSession,
    work: Option<&WorkSummary>,
    collection: CollectionSignals,
) -> LifecycleAssessment {
    let base = assess_session_with_collection(session, collection);
    let pending_from_work = work.and_then(|work| work_pending_entry(session, work));
    let state_from_work = if base.state == LifecycleState::Unconfirmed {
        work_lifecycle_fallback(work)
    } else {
        None
    };
    if pending_from_work.is_none() && state_from_work.is_none() {
        return base;
    }
    let mut augmented = session.clone();
    if let Some((state, reason, turn_id)) = state_from_work {
        augmented.state = Some(state);
        if augmented.reason.is_none() {
            augmented.reason = reason;
        }
        if augmented.turn_id.is_none() {
            augmented.turn_id = turn_id;
        }
    }
    if let Some(request) = pending_from_work {
        augmented.pending_requests.push(request);
    }
    assess_session_with_collection(&augmented, collection)
}

fn observed_from_session(session: &RecordedSession, work: Option<&WorkSummary>) -> ObservedOutcome {
    let mut observed = session
        .home_evidence
        .observed
        .as_deref()
        .cloned()
        .unwrap_or_default();
    observed.changes = observed
        .changes
        .iter()
        .filter_map(|line| safe_text(line, 320))
        .collect::<Vec<_>>();
    observed.checks = observed
        .checks
        .iter()
        .filter_map(|line| safe_text(line, 320))
        .collect::<Vec<_>>();
    observed.git = observed
        .git
        .iter()
        .filter_map(|line| safe_text(line, 320))
        .collect::<Vec<_>>();
    observed.failures = observed
        .failures
        .iter()
        .filter_map(|line| safe_text(line, 320))
        .collect::<Vec<_>>();
    if let Some(work) = work {
        // G-owned HomeEvidence.observed is the richer projection. Only fill a
        // category the recorded observation did not populate yet, so summary
        // wording never duplicates observed facts.
        let summary = ObservedOutcome::from_work_summary(work);
        if observed.changes.is_empty() {
            observed.changes = summary.changes;
        }
        if observed.checks.is_empty() {
            observed.checks = summary.checks;
        }
        if observed.git.is_empty() {
            observed.git = summary.git;
        }
        if observed.failures.is_empty() {
            observed.failures = summary.failures;
        }
    }
    // Keep each bucket deduplicated after merging summary facts.
    for bucket in [
        &mut observed.changes,
        &mut observed.checks,
        &mut observed.git,
        &mut observed.failures,
    ] {
        let mut deduped: Vec<String> = Vec::new();
        for line in bucket.iter() {
            if !deduped
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(line))
            {
                deduped.push(line.clone());
            }
        }
        *bucket = deduped;
    }
    observed
}

fn observed_facts(observed: &ObservedOutcome) -> Vec<OutcomeFact> {
    observed.facts()
}

fn push_attention(attention: &mut Vec<AttentionItem>, reason: &str, action: Option<NextAction>) {
    let Some(reason) = safe_text(reason, 240) else {
        return;
    };
    if attention
        .iter()
        .any(|item: &AttentionItem| item.reason.eq_ignore_ascii_case(&reason))
    {
        return;
    }
    attention.push(AttentionItem {
        reason,
        next_action: action,
    });
}

fn lifecycle_status_label(state: LifecycleState, _reviewed: bool) -> &'static str {
    match state {
        LifecycleState::Working => "Working",
        LifecycleState::WaitingForInput => "Input",
        LifecycleState::WaitingForApproval => "Approval",
        LifecycleState::WaitingForResponse => "Waiting",
        LifecycleState::Completed => "Completed",
        LifecycleState::Failed => "Failed",
        LifecycleState::Interrupted => "Interrupted",
        LifecycleState::Blocked => "Blocked",
        LifecycleState::Paused => "Paused",
        LifecycleState::Cancelled => "Cancelled",
        LifecycleState::Inactive => "Inactive",
        LifecycleState::Unconfirmed => "Unconfirmed",
    }
}

fn map_suggested_action(action: SuggestedAction) -> NextAction {
    let intent = match action.kind {
        SuggestedActionKind::ApproveOrDeny
        | SuggestedActionKind::AnswerInput
        | SuggestedActionKind::RespondToRequest => ActionIntent::InspectAccess,
        SuggestedActionKind::InspectFailedTurn
        | SuggestedActionKind::InspectBlockedTurn
        | SuggestedActionKind::InspectWorkerFailure
        | SuggestedActionKind::InspectStall
        | SuggestedActionKind::InspectCollection => ActionIntent::InspectEvidence,
        SuggestedActionKind::InspectInterruptedTurn | SuggestedActionKind::OpenActivity => {
            ActionIntent::OpenActivity
        }
        SuggestedActionKind::ReloadCollection | SuggestedActionKind::WaitForCollection => {
            ActionIntent::OpenReview
        }
        SuggestedActionKind::OpenReview => ActionIntent::OpenReview,
    };
    NextAction::new(action.label, action.key, intent)
}

fn project_attention(
    assessment: &LifecycleAssessment,
    observed: &ObservedOutcome,
    work: Option<&WorkSummary>,
) -> Vec<AttentionItem> {
    let mut attention = Vec::new();
    for item in &assessment.attention {
        let reason =
            human_reason_text(&item.reason).unwrap_or_else(|| assessment.state.label().to_owned());
        push_attention(
            &mut attention,
            &reason,
            Some(map_suggested_action(item.next_action)),
        );
    }
    for failure in &observed.failures {
        let Some(failure) = safe_text(failure, 240) else {
            continue;
        };
        if !attention.iter().any(|item| {
            item.reason
                .to_ascii_lowercase()
                .contains(&failure.to_ascii_lowercase())
                || failure
                    .to_ascii_lowercase()
                    .contains(&item.reason.to_ascii_lowercase())
        }) {
            push_attention(
                &mut attention,
                &failure,
                Some(NextAction::new(
                    "Inspect failed evidence",
                    Some('s'),
                    ActionIntent::InspectEvidence,
                )),
            );
        }
    }
    // A typed verification failure without observed failure evidence is still
    // a current concern, never folded into a clean completed row.
    if attention.is_empty()
        && let Some(work) = work
        && work
            .verification
            .known()
            .is_some_and(|verification| verification.status == VerificationStatus::Failed)
    {
        push_attention(
            &mut attention,
            "Verification failed",
            Some(NextAction::new(
                "Inspect failed evidence",
                Some('s'),
                ActionIntent::InspectEvidence,
            )),
        );
    }
    attention
}

fn condition_for(assessment: &LifecycleAssessment, attention: &[AttentionItem]) -> AgentCondition {
    if assessment.needs_attention() || !attention.is_empty() {
        AgentCondition::NeedsAttention
    } else {
        match assessment.state {
            LifecycleState::Working => AgentCondition::Working,
            LifecycleState::Completed => AgentCondition::Completed,
            _ => AgentCondition::Other,
        }
    }
}

fn status_label_for(
    session: &RecordedSession,
    assessment: &LifecycleAssessment,
    observed: &ObservedOutcome,
    condition: AgentCondition,
) -> &'static str {
    if condition == AgentCondition::NeedsAttention
        && !assessment.state.needs_attention()
        && !observed.failures.is_empty()
    {
        return "Failed";
    }
    lifecycle_status_label(assessment.state, session.reviewed)
}

fn is_meaningful_action(kind: WorkActionKind) -> bool {
    !matches!(
        kind,
        WorkActionKind::Lifecycle | WorkActionKind::Session | WorkActionKind::UserRequest
    )
}

fn latest_action_label(work: &WorkSummary) -> Option<String> {
    let action = work.latest_action.known()?;
    if !is_meaningful_action(action.kind) {
        return None;
    }
    safe_text(&action.label, 200)
}

/// Machine reason codes (e.g. `opencode_idle_succeeded`) are not meaningful
/// row summaries. Shape-only filter: shared code never names a provider.
fn machine_reason_code(text: &str) -> bool {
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

fn human_reason_text(text: &str) -> Option<String> {
    let text = safe_text(text, 200)?;
    if let Some((prefix, suffix)) = text.rsplit_once(':')
        && machine_reason_code(suffix)
    {
        let prefix = prefix.trim();
        return (!prefix.is_empty()).then(|| prefix.to_owned());
    }
    (!machine_reason_code(&text)).then_some(text)
}

fn state_reason_text(text: &str) -> Option<String> {
    human_reason_text(text)
}

fn home_review_detail(review: &HomeReview) -> Option<String> {
    review
        .summary
        .as_deref()
        .and_then(|text| safe_text(text, 240))
}

fn outcome_detail(
    session: &RecordedSession,
    work: Option<&WorkSummary>,
    assessment: &LifecycleAssessment,
    observed: &ObservedOutcome,
    attention: &[AttentionItem],
    condition: AgentCondition,
) -> Option<String> {
    let last_activity = || {
        session
            .native_context
            .as_deref()
            .and_then(|context| safe_text(context.last_activity.as_deref()?, 200))
    };
    match condition {
        AgentCondition::NeedsAttention => attention
            .first()
            .map(|item| item.reason.clone())
            .or_else(|| safe_text(&assessment.reason, 200)),
        AgentCondition::Working => last_activity()
            .or_else(|| work.and_then(latest_action_label))
            .or_else(|| observed.lines().into_iter().next())
            .or_else(|| Some("Work in progress · no recent activity recorded".into())),
        AgentCondition::Completed => observed
            .lines()
            .into_iter()
            .next()
            .or_else(|| {
                session
                    .home_evidence
                    .review
                    .as_deref()
                    .and_then(home_review_detail)
            })
            .or_else(|| work.and_then(latest_action_label))
            .or_else(last_activity)
            .or_else(|| session.reason.as_deref().and_then(human_reason_text)),
        AgentCondition::Other => session
            .reason
            .as_deref()
            .and_then(human_reason_text)
            .or_else(|| work.and_then(latest_action_label))
            .or_else(|| observed.lines().into_iter().next())
            .or_else(last_activity)
            .or_else(|| state_reason_text(&assessment.reason)),
    }
}

fn classify_outcome(
    session: &RecordedSession,
    work: Option<&WorkSummary>,
    state: LifecycleState,
    observed: &ObservedOutcome,
    condition: AgentCondition,
) -> OutcomeKind {
    if condition == AgentCondition::NeedsAttention && state == LifecycleState::WaitingForApproval {
        return OutcomeKind::Approval;
    }
    let state_failure = matches!(
        state,
        LifecycleState::Failed | LifecycleState::Interrupted | LifecycleState::Blocked
    );
    let work_failure = work.is_some_and(|work| {
        work.outcome.known().is_some_and(|outcome| {
            matches!(
                outcome.state,
                OutcomeState::Failed | OutcomeState::Interrupted
            )
        }) || work
            .verification
            .known()
            .is_some_and(|verification| verification.status == VerificationStatus::Failed)
    });
    let worker_failure = session
        .worker_failures
        .iter()
        .any(|worker| agenturm_kernel::is_failure_outcome(&worker.state));
    if condition == AgentCondition::NeedsAttention
        && (state_failure || work_failure || worker_failure || !observed.failures.is_empty())
    {
        return OutcomeKind::Failure;
    }
    if session.relationship_kind == Some(agenturm_kernel::RelationshipKind::Delegated)
        || session.worker_id.is_some()
        || work
            .and_then(|work| work.latest_action.known())
            .is_some_and(|action| action.kind == WorkActionKind::Delegation)
    {
        return OutcomeKind::Delegation;
    }
    if let Some(action) = work.and_then(|work| work.latest_action.known()) {
        match action.kind {
            WorkActionKind::PullRequest => return OutcomeKind::GitAdministration,
            WorkActionKind::Verification => return OutcomeKind::Review,
            WorkActionKind::Delegation => return OutcomeKind::Delegation,
            WorkActionKind::FileEdit
            | WorkActionKind::FileChange
            | WorkActionKind::FileOperation => {
                if OutcomeKind::from_label(&action.label) == Some(OutcomeKind::GitAdministration) {
                    return OutcomeKind::GitAdministration;
                }
                return OutcomeKind::Implementation;
            }
            WorkActionKind::Command
            | WorkActionKind::Mcp
            | WorkActionKind::Tool
            | WorkActionKind::Activity
            | WorkActionKind::Diagnostic => {
                if let Some(kind) = OutcomeKind::from_label(&action.label) {
                    return kind;
                }
            }
            _ => {}
        }
    }
    if !observed.changes.is_empty() && observed.git.is_empty() {
        return OutcomeKind::Implementation;
    }
    if !observed.git.is_empty() && observed.changes.is_empty() {
        return OutcomeKind::GitAdministration;
    }
    if !observed.changes.is_empty() {
        return OutcomeKind::Implementation;
    }
    if !observed.checks.is_empty() {
        return OutcomeKind::Review;
    }
    OutcomeKind::Other
}

fn project_agent(
    session: &RecordedSession,
    inputs: OutcomeInputs<'_>,
    collection: CollectionSignals,
) -> (AgentOutcome, Vec<AttentionItem>) {
    let observed = observed_from_session(session, inputs.work);
    let assessment = lifecycle_assessment(session, inputs.work, collection);
    let mut attention = project_attention(&assessment, &observed, inputs.work);
    if let Some(command) = session
        .pending_requests
        .iter()
        .max_by_key(|request| request.timestamp)
        .filter(|request| {
            request.kind == Some(agenturm_kernel::native_review::NativeRequestKind::Approval)
        })
        .and_then(|request| request.command.as_deref())
        .and_then(human_reason_text)
        && let Some(first) = attention.first_mut()
        && !first
            .reason
            .to_ascii_lowercase()
            .contains(&command.to_ascii_lowercase())
    {
        first.reason = format!("{} · {command}", first.reason);
    }
    let condition = condition_for(&assessment, &attention);
    let status_label = status_label_for(session, &assessment, &observed, condition);
    let detail = outcome_detail(
        session,
        inputs.work,
        &assessment,
        &observed,
        &attention,
        condition,
    );
    let kind = inputs.kind.unwrap_or_else(|| {
        classify_outcome(session, inputs.work, assessment.state, &observed, condition)
    });
    let attention_reason = if condition == AgentCondition::NeedsAttention {
        attention
            .first()
            .map(|item| item.reason.clone())
            .or_else(|| safe_text(&assessment.reason, 200))
    } else {
        None
    };
    let next_action = attention
        .first()
        .and_then(|item| item.next_action.clone())
        .or_else(|| default_next_action(condition));
    let turn_id = assessment
        .current_turn_id
        .clone()
        .or_else(|| session.turn_id.clone())
        .or_else(|| work_turn_id(inputs.work));
    let parent = session
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|parent| !parent.is_empty())
        .map(|parent| OutcomeIdentity {
            source_id: session.harness_id.clone(),
            session_id: parent.to_owned(),
            worker_id: None,
        });
    let agent = AgentOutcome {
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
        kind,
        turn_id,
    };
    (agent, attention)
}

fn session_display_title(session: &RecordedSession) -> String {
    let title = session.display_name().trim().to_owned();
    if title.is_empty() {
        "Untitled session".into()
    } else {
        title
    }
}

/// Build one outcome-first Agents row from recorded metadata and observed facts.
pub fn agent_outcome(session: &RecordedSession) -> AgentOutcome {
    agent_outcome_with(session, OutcomeInputs::default())
}

/// Build one Agents row with optional work-summary and operation
/// classification inputs and the shared lifecycle assessment.
pub fn agent_outcome_with(session: &RecordedSession, inputs: OutcomeInputs<'_>) -> AgentOutcome {
    agent_outcome_with_collection(session, inputs, CollectionSignals::default())
}

/// Build one Agents row with explicit collector signals kept separate from
/// agent lifecycle, attention and status.
pub fn agent_outcome_with_collection(
    session: &RecordedSession,
    inputs: OutcomeInputs<'_>,
    collection: CollectionSignals,
) -> AgentOutcome {
    project_agent(session, inputs, collection).0
}

/// Convenience wrapper for callers that have a [`WorkSummary`] but no explicit
/// operation classification.
pub fn agent_outcome_with_work_summary(
    session: &RecordedSession,
    work: Option<&WorkSummary>,
) -> AgentOutcome {
    agent_outcome_with(session, OutcomeInputs { work, kind: None })
}

fn default_next_action(condition: AgentCondition) -> Option<NextAction> {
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
        AgentCondition::Other => Some(NextAction::new(
            "Open Review",
            None,
            ActionIntent::OpenReview,
        )),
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

fn review_part(part: &ConversationPart) -> ReviewText {
    let state = part_state(part);
    let mut text = match &part.state {
        ConversationPartState::Available => match part.excerpt.as_deref() {
            Some(text) if !text.is_empty() => ReviewText {
                text: Some(text.to_owned()),
                state: DisclosureState::Available,
                notice: None,
            },
            _ => ReviewText::with_state(
                DisclosureState::Unavailable,
                Some("No verified excerpt is available".into()),
            ),
        },
        ConversationPartState::PermissionRequired(reason) => {
            ReviewText::with_state(DisclosureState::NeedsPermission, reason_notice(reason))
        }
        ConversationPartState::Denied(reason) => {
            ReviewText::with_state(DisclosureState::Denied, reason_notice(reason))
        }
        ConversationPartState::Unavailable(reason) => {
            ReviewText::with_state(DisclosureState::Unavailable, reason_notice(reason))
        }
        ConversationPartState::Stale(reason) => {
            ReviewText::with_state(DisclosureState::Stale, reason_notice(reason))
        }
    };
    if text.state != state {
        text.state = state;
    }
    text
}

fn reason_notice(reason: &str) -> Option<String> {
    Some(safe_text(reason, 200).unwrap_or_else(|| "unavailable".into()))
}

fn review_section(
    part: Option<&ConversationPart>,
    expected: ConversationPartKind,
) -> Option<ReviewText> {
    let part = part?;
    if part.kind != expected {
        return Some(ReviewText::with_state(
            DisclosureState::Unavailable,
            Some("Recorded conversation section does not match".into()),
        ));
    }
    Some(review_part(part))
}

fn page_matches_identity(
    page: &ConversationPage,
    identity: &OutcomeIdentity,
    turn_id: Option<&str>,
) -> bool {
    identity.matches_anchor_turn(&page.anchor, turn_id)
}

fn reply_entry_matches(
    entry: &ReplyEntry,
    part: &ConversationPart,
    identity: &OutcomeIdentity,
) -> bool {
    entry.anchor.source == identity.source_id
        && entry.anchor.session == identity.session_id
        && entry.anchor.worker == identity.worker_id
        && entry.event_id == part.event_id
        && entry.revision == part.revision
        && entry
            .anchor
            .turn
            .as_deref()
            .is_none_or(|turn| turn == part.turn_id)
}

fn reply_section(
    part: Option<&ConversationPart>,
    page: &ConversationPage,
    identity: &OutcomeIdentity,
    access: Option<&ConversationAccess>,
    access_mismatch: bool,
) -> Option<ReviewText> {
    if access_mismatch {
        return Some(ReviewText::with_state(
            DisclosureState::NeedsPermission,
            Some("Reply access belongs to a different source".into()),
        ));
    }
    if let Some(access) = access
        && !access.granted
    {
        return Some(ReviewText::with_state(
            DisclosureState::NeedsPermission,
            Some("Agent reply needs separate content approval for this source".into()),
        ));
    }
    let part = part?;
    if part.kind != ConversationPartKind::Reply {
        return Some(ReviewText::with_state(
            DisclosureState::Unavailable,
            Some("Recorded conversation section does not match".into()),
        ));
    }
    if let Some(entry) = page.reply_entry.as_ref()
        && !reply_entry_matches(entry, part, identity)
    {
        return Some(ReviewText::with_state(
            DisclosureState::Stale,
            Some("Reply selection does not match this conversation".into()),
        ));
    }
    Some(review_part(part))
}

/// Map one selected [`ConversationPage`] onto the typed Review sections using
/// exact session identity and turn. Any mismatch hides all bodies.
pub fn review_sections(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
) -> ReviewSections {
    let turn_id = assess_session(session)
        .current_turn_id
        .or_else(|| session.turn_id.clone());
    review_sections_for_turn(
        &OutcomeIdentity::from_session(session),
        turn_id.as_deref(),
        conversation,
    )
}

/// Identity-based variant of [`review_sections`] used when Review already
/// holds the shared outcome identity and no pinned turn is needed.
pub fn review_sections_for(
    identity: &OutcomeIdentity,
    conversation: Option<&ConversationPage>,
) -> ReviewSections {
    review_sections_for_turn(identity, None, conversation)
}

/// Exact identity-plus-turn variant of [`review_sections`].
pub fn review_sections_for_turn(
    identity: &OutcomeIdentity,
    turn_id: Option<&str>,
    conversation: Option<&ConversationPage>,
) -> ReviewSections {
    let Some(page) = conversation else {
        return ReviewSections::default();
    };
    if !page_matches_identity(page, identity, turn_id) {
        return ReviewSections {
            reply: Some(ReviewText::with_state(
                DisclosureState::Stale,
                Some("Conversation selection changed; reopen this session".into()),
            )),
            notice: Some("Conversation selection changed; reopen this session".into()),
            selection_matches: false,
            ..ReviewSections::default()
        };
    }
    let access = page
        .access
        .as_ref()
        .filter(|access| access.source_id == identity.source_id);
    let access_mismatch = page.access.is_some() && access.is_none();
    let request = review_section(page.request.as_ref(), ConversationPartKind::Request);
    let follow_up = review_section(
        page.latest_instruction.as_ref(),
        ConversationPartKind::LatestInstruction,
    );
    let pending_question = review_section(
        page.pending_question.as_ref(),
        ConversationPartKind::PendingQuestion,
    );
    let reply = if page.pending_question.is_some() {
        // A pending question closes the turn boundary: never pair an earlier
        // reply with the new question.
        Some(ReviewText::with_state(
            DisclosureState::Unavailable,
            Some("No reply captured for this turn".into()),
        ))
    } else {
        reply_section(page.reply.as_ref(), page, identity, access, access_mismatch)
    };
    let mut notices = Vec::new();
    if let Some(notice) = page.notice.as_deref().and_then(|text| safe_text(text, 240)) {
        notices.push(notice);
    }
    if access_mismatch {
        notices.push("Reply access does not belong to this source".into());
    }
    let notice = if notices.is_empty() {
        None
    } else {
        Some(notices.join(" · "))
    };
    ReviewSections {
        request,
        follow_up,
        pending_question,
        reply,
        access_source: access.and_then(|access| safe_text(&access.source_label, 120)),
        can_enable_replies: access.is_some_and(|access| access.can_grant) && !access_mismatch,
        can_revoke_replies: access.is_some_and(|access| access.granted) && !access_mismatch,
        notice,
        truncated: page.truncated,
        selection_matches: true,
    }
}

/// Build the shared Review reading model for one exact session/worker. Any
/// conversation body comes only from the supplied authorized `ConversationPage`.
pub fn review_outcome(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
) -> ReviewOutcome {
    review_outcome_with(session, conversation, OutcomeInputs::default())
}

/// Review projection with the same lifecycle/work-summary and operation
/// classification inputs as the Agents row, keeping identity, status,
/// outcome, attention and next action identical.
pub fn review_outcome_with(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
    inputs: OutcomeInputs<'_>,
) -> ReviewOutcome {
    review_outcome_with_collection(session, conversation, inputs, CollectionSignals::default())
}

/// Review projection with explicit collector signals kept separate from agent
/// lifecycle, attention and status.
pub fn review_outcome_with_collection(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
    inputs: OutcomeInputs<'_>,
    collection: CollectionSignals,
) -> ReviewOutcome {
    let (agent, mut needs_attention) = project_agent(session, inputs, collection);
    let sections =
        review_sections_for_turn(&agent.identity, agent.turn_id.as_deref(), conversation);
    let mut observed_work = observed_facts(&agent.observed);
    if let Some(activity) = session
        .native_context
        .as_deref()
        .and_then(|context| context.last_activity.as_deref())
        .and_then(human_reason_text)
        .filter(|activity| {
            !activity.starts_with("File operation")
                && !activity.starts_with("Shell command")
                && !activity.starts_with("Tool call")
                && !activity.starts_with("MCP call")
                && !observed_work
                    .iter()
                    .any(|fact| fact.text.eq_ignore_ascii_case(activity))
        })
    {
        observed_work.push(OutcomeFact {
            kind: FactKind::Activity,
            text: activity,
            observed: true,
        });
    }
    if agent.condition == AgentCondition::NeedsAttention && needs_attention.is_empty() {
        needs_attention.push(AttentionItem {
            reason: agent
                .attention_reason
                .clone()
                .unwrap_or_else(|| agent.detail.clone()),
            next_action: agent.next_action.clone(),
        });
    }
    ReviewOutcome {
        identity: agent.identity,
        title: agent.title,
        condition: agent.condition,
        status_label: agent.status_label,
        status_detail: Some(agent.detail),
        request: sections.request,
        follow_up: sections.follow_up,
        reply: sections.reply,
        reply_access_source: sections.access_source,
        reply_can_enable: sections.can_enable_replies,
        reply_can_revoke: sections.can_revoke_replies,
        observed_work,
        needs_attention,
        next_action: agent.next_action,
        reviewed: agent.reviewed,
        updated_at_unix_ns: agent.updated_at_unix_ns,
        snapshot_id: agent.snapshot_id,
        kind: agent.kind,
        pending_question: sections.pending_question,
        conversation_notice: sections.notice,
        conversation_truncated: sections.truncated,
        turn_id: agent.turn_id,
    }
}

/// Convenience wrapper combining a [`WorkSummary`] with the Review projection.
pub fn review_outcome_with_work_summary(
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
    work: Option<&WorkSummary>,
) -> ReviewOutcome {
    review_outcome_with(session, conversation, OutcomeInputs { work, kind: None })
}

fn compare_outcomes(left: &AgentOutcome, right: &AgentOutcome) -> Ordering {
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
}

/// Order rows for the Agents screen: actionable first, then active, then
/// completed, newest recorded activity within each section, stable identity
/// as the final tie-break. Callers freeze this order while navigating.
pub fn rank_outcomes(rows: &mut [AgentOutcome]) {
    rows.sort_by(compare_outcomes);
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

/// One parent outcome with its delegated worker rows nested underneath. Every
/// child remains an [`AgentOutcome`] with its own exact identity and can be
/// selected independently through [`AgentSections::selectable`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentGroup {
    pub outcome: AgentOutcome,
    pub children: Vec<AgentGroup>,
}

/// One selectable row in flattened Agents display order. `depth` and `parent`
/// preserve nesting while the outcome's own identity remains the selection
/// key, so delegated workers never collapse into their parent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentSelection<'a> {
    pub outcome: &'a AgentOutcome,
    pub section: AgentSectionKind,
    pub depth: u8,
    pub has_children: bool,
    pub parent: Option<&'a OutcomeIdentity>,
}

/// Grouped Agents sections: NeedsAttention, Working and Completed. Delegated
/// workers are nested under their parent inside the parent's section; a
/// worker whose parent is absent stays a top-level row in its own section.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AgentSections {
    pub needs_attention: Vec<AgentGroup>,
    pub working: Vec<AgentGroup>,
    pub completed: Vec<AgentGroup>,
}

impl AgentSections {
    pub fn section(&self, section: AgentSectionKind) -> &[AgentGroup] {
        match section {
            AgentSectionKind::NeedsAttention => &self.needs_attention,
            AgentSectionKind::Working => &self.working,
            AgentSectionKind::Completed => &self.completed,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.needs_attention.is_empty() && self.working.is_empty() && self.completed.is_empty()
    }

    /// All rows in display order: parent then nested children, each with its
    /// own outcome identity and depth so every row can be selected directly.
    pub fn selectable(&self) -> Vec<AgentSelection<'_>> {
        fn push_group<'a>(
            selection: &mut Vec<AgentSelection<'a>>,
            section: AgentSectionKind,
            group: &'a AgentGroup,
            depth: u8,
            parent: Option<&'a OutcomeIdentity>,
        ) {
            selection.push(AgentSelection {
                outcome: &group.outcome,
                section,
                depth,
                has_children: !group.children.is_empty(),
                parent,
            });
            for child in &group.children {
                push_group(
                    selection,
                    section,
                    child,
                    depth.saturating_add(1),
                    Some(&group.outcome.identity),
                );
            }
        }
        let mut selection = Vec::new();
        for (section, groups) in [
            (AgentSectionKind::NeedsAttention, &self.needs_attention),
            (AgentSectionKind::Working, &self.working),
            (AgentSectionKind::Completed, &self.completed),
        ] {
            for group in groups {
                push_group(&mut selection, section, group, 0, None);
            }
        }
        selection
    }

    pub fn len(&self) -> usize {
        self.selectable().len()
    }

    pub fn counts(&self) -> OutcomeCounts {
        let mut counts = OutcomeCounts::default();
        for row in self.selectable() {
            counts.all += 1;
            match row.outcome.condition {
                AgentCondition::NeedsAttention => counts.needs_attention += 1,
                AgentCondition::Working => counts.working += 1,
                AgentCondition::Completed | AgentCondition::Other => counts.completed += 1,
            }
        }
        counts
    }
}

/// Build Agents sections with delegated workers nested under their parent.
/// Relative order follows [`rank_outcomes`] within every sibling list.
pub fn group_outcomes(rows: &[AgentOutcome]) -> AgentSections {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&left, &right| {
        compare_outcomes(&rows[left], &rows[right]).then_with(|| left.cmp(&right))
    });

    let mut parent_of: Vec<Option<usize>> = vec![None; rows.len()];
    for index in 0..rows.len() {
        let Some(parent) = rows[index].parent.as_ref() else {
            continue;
        };
        let candidate = order
            .iter()
            .copied()
            .find(|&candidate| {
                if candidate == index {
                    return false;
                }
                let row = &rows[candidate];
                row.identity.source_id == parent.source_id
                    && row.identity.session_id == parent.session_id
                    && match parent.worker_id.as_deref() {
                        Some(worker) => row.identity.worker_id.as_deref() == Some(worker),
                        None => row.identity.worker_id.is_none(),
                    }
            })
            .or_else(|| {
                if parent.worker_id.is_some() {
                    return None;
                }
                order.iter().copied().find(|&candidate| {
                    candidate != index
                        && rows[candidate].identity.source_id == parent.source_id
                        && rows[candidate].identity.session_id == parent.session_id
                        && rows[candidate].identity.worker_id.is_none()
                })
            });
        parent_of[index] = candidate;
    }
    // Break any recorded parent cycle deterministically so every row is
    // reachable exactly once.
    for start in 0..rows.len() {
        let mut seen = std::collections::BTreeSet::new();
        let mut current = Some(start);
        while let Some(index) = current {
            if !seen.insert(index) {
                parent_of[index] = None;
                break;
            }
            current = parent_of[index];
        }
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut roots = Vec::new();
    for (index, parent) in parent_of.iter().copied().enumerate() {
        match parent {
            Some(parent) => children[parent].push(index),
            None => roots.push(index),
        }
    }
    fn build_group(index: usize, rows: &[AgentOutcome], children: &[Vec<usize>]) -> AgentGroup {
        let mut child_indices = children[index].clone();
        child_indices.sort_by(|&left, &right| compare_outcomes(&rows[left], &rows[right]));
        AgentGroup {
            outcome: rows[index].clone(),
            children: child_indices
                .into_iter()
                .map(|child| build_group(child, rows, children))
                .collect(),
        }
    }
    let mut sections = AgentSections::default();
    for root in roots {
        let group = build_group(root, rows, &children);
        match AgentSectionKind::from_condition(group.outcome.condition) {
            AgentSectionKind::NeedsAttention => sections.needs_attention.push(group),
            AgentSectionKind::Working => sections.working.push(group),
            AgentSectionKind::Completed => sections.completed.push(group),
        }
    }
    for groups in [
        &mut sections.needs_attention,
        &mut sections.working,
        &mut sections.completed,
    ] {
        groups.sort_by(|left, right| compare_outcomes(&left.outcome, &right.outcome));
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HomeEvidence, RecordedTurn, ReviewVersion};
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::work_summary::{
        ActionSummary, CheckFact, CoverageState, EvidenceCoverage, FactRef, OutcomeSummary,
        PendingRequestSummary, ReportedChangeFact, ReportedChangesSummary, SourceSessionKey,
        SourceSessionSummary, SummaryValue, VerificationSummary, WORK_SUMMARY_CONTRACT_VERSION,
        WorkSummaryScope,
    };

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

    fn fact(session: &RecordedSession) -> FactRef {
        FactRef {
            source_id: ExtensionId::parse(session.harness_id.clone()).unwrap(),
            session_id: Some(session.session_id.clone()),
            worker_id: session.worker_id.clone(),
            turn_id: session.turn_id.clone(),
            operation_id: None,
            event_id: "event-1".into(),
            revision: 0,
            observed_at_unix_ns: Some(1),
            snapshot_id: Some(session.snapshot_id),
        }
    }

    fn work_summary(session: &RecordedSession) -> WorkSummary {
        WorkSummary {
            contract_version: WORK_SUMMARY_CONTRACT_VERSION,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: ExtensionId::parse(session.harness_id.clone()).unwrap(),
                    session_id: session.session_id.clone(),
                },
                turn_worker: None,
                snapshot_id: Some(session.snapshot_id),
            },
            task: SummaryValue::Unknown,
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Absent,
                updated_at_unix_ns: Some(session.updated_at_unix_ns),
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
                snapshot_id: Some(session.snapshot_id),
                reasons: Vec::new(),
            },
        }
    }

    fn set_outcome(work: &mut WorkSummary, session: &RecordedSession, state: OutcomeState) {
        work.outcome = SummaryValue::Known(OutcomeSummary {
            state,
            reason_code: None,
            fact: fact(session),
        });
    }

    fn set_action(
        work: &mut WorkSummary,
        session: &RecordedSession,
        kind: WorkActionKind,
        result: ActionResult,
        label: &str,
    ) {
        work.latest_action = SummaryValue::Known(ActionSummary {
            kind,
            result,
            label: label.into(),
            fact: fact(session),
        });
    }

    fn assert_agent_review_agree(session: &RecordedSession, work: Option<&WorkSummary>) {
        let inputs = OutcomeInputs { work, kind: None };
        let agent = agent_outcome_with(session, inputs);
        let review = review_outcome_with(session, None, inputs);
        assert_eq!(agent.identity, review.identity);
        assert_eq!(agent.title, review.title);
        assert_eq!(agent.condition, review.condition);
        assert_eq!(agent.status_label, review.status_label);
        assert_eq!(agent.kind, review.kind);
        assert_eq!(Some(agent.detail.clone()), review.status_detail);
        assert_eq!(agent.next_action, review.next_action);
        assert_eq!(agent.reviewed, review.reviewed);
        assert_eq!(agent.updated_at_unix_ns, review.updated_at_unix_ns);
        assert_eq!(agent.snapshot_id, review.snapshot_id);
        assert_eq!(agent.turn_id, review.turn_id);
        if agent.condition == AgentCondition::NeedsAttention {
            assert_eq!(
                agent.attention_reason,
                review
                    .needs_attention
                    .first()
                    .map(|item| item.reason.clone())
            );
        } else {
            assert_eq!(agent.attention_reason, None);
        }
    }

    fn page_anchor(session: &RecordedSession) -> WorkAnchor {
        WorkAnchor {
            source: session.harness_id.clone(),
            session: session.session_id.clone(),
            worker: session.worker_id.clone(),
            turn: None,
        }
    }

    fn granted_access(session: &RecordedSession) -> ConversationAccess {
        ConversationAccess {
            source_id: session.harness_id.clone(),
            content_kind: "example.assistant_text".into(),
            source_label: "Example".into(),
            permits: "Visible answer text only".into(),
            revoke_hint: "revoke".into(),
            grant_hint: "grant".into(),
            can_grant: true,
            granted: true,
        }
    }

    fn part(
        kind: ConversationPartKind,
        event: &str,
        text: Option<&str>,
        state: ConversationPartState,
    ) -> ConversationPart {
        ConversationPart {
            kind,
            event_id: event.into(),
            revision: 0,
            turn_id: "turn-1".into(),
            timestamp: 1,
            finality: (kind == ConversationPartKind::Reply)
                .then_some(crate::ReplyFinality::Complete),
            excerpt: text.map(str::to_owned),
            state,
        }
    }

    fn conversation_page(
        session: &RecordedSession,
        access: Option<ConversationAccess>,
        reply: Option<ConversationPart>,
    ) -> ConversationPage {
        ConversationPage {
            anchor: page_anchor(session),
            snapshot_id: session.snapshot_id,
            request_generation: 1,
            history_identity: None,
            access,
            request: None,
            latest_instruction: None,
            pending_question: None,
            reply_entry: reply.as_ref().map(|reply| ReplyEntry {
                anchor: WorkAnchor {
                    source: session.harness_id.clone(),
                    session: session.session_id.clone(),
                    worker: session.worker_id.clone(),
                    turn: Some(reply.turn_id.clone()),
                },
                event_id: reply.event_id.clone(),
                revision: reply.revision,
                timestamp: reply.timestamp,
                snapshot_id: Some(session.snapshot_id),
                history_identity: None,
                finality: crate::ReplyFinality::Complete,
            }),
            reply,
            truncated: false,
            notice: None,
        }
    }

    fn push_request(
        session: &mut RecordedSession,
        kind: Option<agenturm_kernel::native_review::NativeRequestKind>,
        turn: Option<&str>,
        at: u64,
        reason: &str,
    ) {
        session.pending_requests.push(RequestEntry {
            owner: WorkAnchor {
                source: session.harness_id.clone(),
                session: session.session_id.clone(),
                worker: session.worker_id.clone(),
                turn: turn.map(str::to_owned),
            },
            event_id: format!("request-{at}"),
            revision: 1,
            timestamp: at,
            reason: reason.into(),
            kind,
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: session.snapshot_id,
                history_identity: None,
            },
        });
    }

    fn set_review_turn(
        session: &mut RecordedSession,
        turn_id: &str,
        state: &str,
        observed_at_unix_ns: u64,
    ) {
        session.home_evidence.review = Some(Box::new(HomeReview {
            turn: RecordedTurn {
                harness_id: session.harness_id.clone(),
                session_id: session.session_id.clone(),
                turn_id: turn_id.into(),
                worker_id: session.worker_id.clone(),
                snapshot_id: session.snapshot_id,
                observed_at_unix_ns,
                lifecycle: Some((state.into(), None)),
            },
            changed_at_unix_ns: observed_at_unix_ns,
            summary: None,
        }));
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
        assert!(outcome.detail_is_observed());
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
        assert_eq!(outcome.kind, OutcomeKind::Approval);
        assert!(
            outcome
                .attention_reason
                .unwrap()
                .contains("deployment permission")
        );
        assert!(outcome.next_action.is_some());
        assert_agent_review_agree(&row, None);
    }

    #[test]
    fn active_turn_is_working() {
        let row = session(Some("running"), "Optimize SQLite queries");
        let outcome = agent_outcome(&row);
        assert_eq!(outcome.condition, AgentCondition::Working);
        assert_eq!(outcome.status_label, "Working");
        assert_agent_review_agree(&row, None);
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
        let mut access = granted_access(&row);
        access.granted = false;
        let page = conversation_page(
            &row,
            Some(access),
            Some(part(
                ConversationPartKind::Reply,
                "e",
                Some("PRIVATE MUST NOT LEAK"),
                ConversationPartState::PermissionRequired("approval required".into()),
            )),
        );
        let review = review_outcome(&row, Some(&page));
        assert!(review.shows_enable_replies());
        assert!(!format!("{review:?}").contains("PRIVATE MUST NOT LEAK"));
        let reply = review.reply.unwrap();
        assert_eq!(reply.state, DisclosureState::NeedsPermission);
        assert_eq!(reply.text, None);
    }

    #[test]
    fn implementation_session_projects_reported_edits_and_checks() {
        let row = session(Some("completed"), "Implement CSV export");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        set_action(
            &mut work,
            &row,
            WorkActionKind::FileEdit,
            ActionResult::Recorded,
            "File edit reported",
        );
        work.reported_changes = SummaryValue::Known(ReportedChangesSummary {
            records_total: SummaryValue::Known(1),
            added: SummaryValue::Known(12),
            updated: SummaryValue::Known(2),
            deleted: SummaryValue::NotApplicable,
            moved: SummaryValue::NotApplicable,
            reported_targets: SummaryValue::Unknown,
            records: vec![ReportedChangeFact {
                evidence: ChangeEvidence::ReportedEdit,
                added: SummaryValue::Known(12),
                updated: SummaryValue::Known(2),
                deleted: SummaryValue::NotApplicable,
                moved: SummaryValue::NotApplicable,
                files: SummaryValue::NotApplicable,
                fact: fact(&row),
            }],
            records_truncated: false,
        });
        work.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Passed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(0),
            checks: vec![CheckFact {
                category: "tests".into(),
                result: CheckResult::Passed,
                fact: fact(&row),
            }],
            checks_truncated: false,
        });
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.kind, OutcomeKind::Implementation);
        assert_eq!(agent.detail, "Reported edits: +12 ~2");
        assert!(agent.detail_is_observed());
        assert!(
            agent
                .observed
                .changes
                .iter()
                .any(|line| line == "Reported edits: +12 ~2")
        );
        assert!(
            agent
                .observed
                .checks
                .iter()
                .any(|line| line == "tests passed")
        );
        let review = review_outcome_with_work_summary(&row, None, Some(&work));
        assert!(
            review
                .observed_work
                .iter()
                .all(|fact| fact.observed && fact.provenance_label() == "Observed")
        );
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn research_session_uses_recorded_activity_without_claims() {
        let row = session(Some("completed"), "Research retry semantics");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        set_action(
            &mut work,
            &row,
            WorkActionKind::Mcp,
            ActionResult::Succeeded,
            "Repository search",
        );
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.kind, OutcomeKind::Research);
        assert_eq!(agent.detail, "Repository search");
        assert!(agent.observed.is_empty());
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn git_administration_session_surfaces_git_facts() {
        let row = session(Some("completed"), "Prepare release branch");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        set_action(
            &mut work,
            &row,
            WorkActionKind::Command,
            ActionResult::Succeeded,
            "Git commit created",
        );
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.kind, OutcomeKind::GitAdministration);
        assert_eq!(agent.detail, "Git commit created");
        assert!(agent.observed.git.contains(&"Git commit created".into()));
        let review = review_outcome_with_work_summary(&row, None, Some(&work));
        assert!(
            review
                .observed_work
                .iter()
                .any(|fact| fact.kind == FactKind::Git && fact.observed)
        );
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn review_session_distinguishes_checks_from_reported_reply() {
        let mut row = session(Some("completed"), "Review checkout changes");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            checks: vec!["18 tests passed".into()],
            ..Default::default()
        }));
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        work.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Passed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(0),
            checks: vec![CheckFact {
                category: "18 tests".into(),
                result: CheckResult::Passed,
                fact: fact(&row),
            }],
            checks_truncated: false,
        });
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.kind, OutcomeKind::Review);
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(
            agent
                .observed
                .checks
                .iter()
                .filter(|line| line.as_str() == "18 tests passed")
                .count(),
            1
        );
        let reported = OutcomeFact::reported(
            FactKind::Change,
            "Reviewed the changes and found no regressions",
        );
        assert!(!reported.observed);
        assert_eq!(reported.provenance_label(), "Agent reported");
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn planning_session_records_plan_activity() {
        let row = session(Some("running"), "Plan migration");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Running);
        set_action(
            &mut work,
            &row,
            WorkActionKind::Activity,
            ActionResult::Recorded,
            "Drafted implementation plan",
        );
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Working);
        assert_eq!(agent.kind, OutcomeKind::Planning);
        assert_eq!(agent.detail, "Drafted implementation plan");
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn delegated_worker_session_projects_delegation_identity() {
        let mut row = session(Some("completed"), "Subagent task");
        row.session_id = "child-session".into();
        row.worker_id = Some("worker-a".into());
        row.parent_session_id = Some("parent-session".into());
        row.relationship_kind = Some(agenturm_kernel::RelationshipKind::Delegated);
        row.turn_id = Some("turn-7".into());
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.kind, OutcomeKind::Delegation);
        assert_eq!(agent.identity.worker_id.as_deref(), Some("worker-a"));
        assert_eq!(agent.turn_id.as_deref(), Some("turn-7"));
        assert_eq!(
            review_outcome(&row, None).turn_id.as_deref(),
            Some("turn-7")
        );
        assert_eq!(
            agent
                .parent
                .as_ref()
                .map(|parent| parent.session_id.as_str()),
            Some("parent-session")
        );
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn failure_session_keeps_failure_attention_and_next_action() {
        let mut row = session(Some("failed"), "Broken migration");
        row.reason = Some("Migration failed".into());
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Failed);
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::NeedsAttention);
        assert_eq!(agent.status_label, "Failed");
        assert_eq!(agent.kind, OutcomeKind::Failure);
        assert!(
            agent
                .attention_reason
                .as_deref()
                .unwrap_or_default()
                .contains("Migration failed")
        );
        assert_eq!(
            agent.next_action.as_ref().map(|action| action.intent),
            Some(ActionIntent::InspectEvidence)
        );
        assert!(
            agent
                .observed
                .failures
                .iter()
                .any(|line| line == "Agent failed")
        );
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn work_summary_pending_approval_without_request_row_is_attention() {
        let row = session(Some("running"), "Deploy");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Running);
        work.pending_request = SummaryValue::Known(PendingRequestSummary {
            kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            reason: PendingRequestReason::Approval,
            seen: Some(false),
            fact: fact(&row),
        });
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::NeedsAttention);
        assert_eq!(agent.status_label, "Approval");
        assert_eq!(agent.kind, OutcomeKind::Approval);
        assert!(agent.attention_reason.is_some());
        assert_agent_review_agree(&row, Some(&work));
    }

    #[test]
    fn work_summary_fills_missing_lifecycle_without_overriding_recorded_state() {
        let row = session(None, "Finish work");
        assert_eq!(agent_outcome(&row).condition, AgentCondition::Other);
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.status_label, "Completed");
        assert_agent_review_agree(&row, Some(&work));

        // A recorded lifecycle state is owned by the shared lifecycle
        // assessment; WorkSummary only fills genuinely missing evidence.
        let stale = session(Some("running"), "Finish work");
        let agent = agent_outcome_with_work_summary(&stale, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Working);
        assert_eq!(agent.status_label, "Working");
        assert_eq!(agent.attention_reason, None);
        assert_agent_review_agree(&stale, Some(&work));
    }

    #[test]
    fn explicit_operation_kind_hook_overrides_fallback_classification() {
        let row = session(Some("completed"), "Task");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        let inputs = OutcomeInputs::with_work_and_kind(&work, OutcomeKind::Research);
        let agent = agent_outcome_with(&row, inputs);
        let review = review_outcome_with(&row, None, inputs);
        assert_eq!(agent.kind, OutcomeKind::Research);
        assert_eq!(review.kind, OutcomeKind::Research);
    }

    #[test]
    fn neutral_operation_labels_classify_into_shared_kinds() {
        assert_eq!(
            OutcomeKind::from_label("git status"),
            Some(OutcomeKind::GitAdministration)
        );
        assert_eq!(OutcomeKind::from_label("grep"), Some(OutcomeKind::Research));
        assert_eq!(
            OutcomeKind::from_label("edit"),
            Some(OutcomeKind::Implementation)
        );
        assert_eq!(
            OutcomeKind::from_label("cargo test"),
            Some(OutcomeKind::Review)
        );
        assert_eq!(
            OutcomeKind::from_label("Draft implementation plan"),
            Some(OutcomeKind::Planning)
        );
        assert_eq!(OutcomeKind::from_label("mystery"), None);
    }

    #[test]
    fn long_reply_is_preserved_in_review_and_never_leaks_into_list() {
        let row = session(Some("completed"), "Review long answer");
        let long_text = format!(
            "{}LONG_REPLY_CANARY_TAIL",
            "A detailed observed answer. ".repeat(80)
        );
        let page = conversation_page(
            &row,
            Some(granted_access(&row)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some(&long_text),
                ConversationPartState::Available,
            )),
        );
        let review = review_outcome(&row, Some(&page));
        let reply = review.reply.unwrap();
        assert_eq!(reply.state, DisclosureState::Available);
        assert_eq!(reply.text.as_deref(), Some(long_text.as_str()));
        let agent = agent_outcome(&row);
        let debug = format!("{agent:?}");
        assert!(!debug.contains("LONG_REPLY_CANARY_TAIL"));
        assert!(!debug.contains("A detailed observed answer."));
    }

    #[test]
    fn pending_question_suppresses_earlier_reply_body() {
        let row = session(Some("completed"), "Review stale pair");
        let mut page = conversation_page(
            &row,
            Some(granted_access(&row)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-old",
                Some("OLD_REPLY_MUST_NOT_APPEAR"),
                ConversationPartState::Available,
            )),
        );
        page.request = Some(part(
            ConversationPartKind::Request,
            "request-old",
            Some("Original request"),
            ConversationPartState::Available,
        ));
        page.pending_question = Some(part(
            ConversationPartKind::PendingQuestion,
            "question-3",
            Some("Third: is the ledger updated?"),
            ConversationPartState::Available,
        ));
        let review = review_outcome(&row, Some(&page));
        assert_eq!(
            review
                .pending_question
                .as_ref()
                .and_then(|question| question.text.as_deref()),
            Some("Third: is the ledger updated?")
        );
        let reply = review.reply.as_ref().unwrap();
        assert_eq!(reply.state, DisclosureState::Unavailable);
        assert_eq!(reply.text, None);
        assert!(!format!("{review:?}").contains("OLD_REPLY_MUST_NOT_APPEAR"));
    }

    #[test]
    fn mismatched_conversation_anchor_hides_all_bodies() {
        let row = session(Some("completed"), "Session A");
        let mut other = session(Some("completed"), "Session B");
        other.session_id = "session-b".into();
        let mut page = conversation_page(
            &other,
            Some(granted_access(&other)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-b",
                Some("CROSS_SESSION_CANARY"),
                ConversationPartState::Available,
            )),
        );
        page.request = Some(part(
            ConversationPartKind::Request,
            "request-b",
            Some("CROSS_REQUEST_CANARY"),
            ConversationPartState::Available,
        ));
        let sections = review_sections(&row, Some(&page));
        assert!(!sections.selection_matches);
        assert!(sections.request.is_none());
        assert!(
            sections
                .reply
                .as_ref()
                .is_some_and(|reply| reply.text.is_none())
        );
        let review = review_outcome(&row, Some(&page));
        let debug = format!("{review:?}");
        assert!(!debug.contains("CROSS_SESSION_CANARY"));
        assert!(!debug.contains("CROSS_REQUEST_CANARY"));
        assert_eq!(review.reply_access_source, None);
    }

    #[test]
    fn ungranted_or_wrong_source_access_hides_available_excerpt() {
        let row = session(Some("completed"), "Review");
        let mut access = granted_access(&row);
        access.granted = false;
        let page = conversation_page(
            &row,
            Some(access),
            Some(part(
                ConversationPartKind::Reply,
                "e",
                Some("UNAPPROVED_CANARY"),
                ConversationPartState::Available,
            )),
        );
        let review = review_outcome(&row, Some(&page));
        assert!(review.shows_enable_replies());
        assert_eq!(
            review
                .reply
                .as_ref()
                .and_then(|reply| reply.text.as_deref()),
            None
        );
        assert!(!format!("{review:?}").contains("UNAPPROVED_CANARY"));

        let mut other_access = granted_access(&row);
        other_access.source_id = "harness.other".into();
        let page = conversation_page(
            &row,
            Some(other_access),
            Some(part(
                ConversationPartKind::Reply,
                "e",
                Some("WRONG_SOURCE_CANARY"),
                ConversationPartState::Available,
            )),
        );
        let review = review_outcome(&row, Some(&page));
        assert!(!review.reply_can_enable);
        assert!(!review.reply_can_revoke);
        assert_eq!(
            review
                .reply
                .as_ref()
                .and_then(|reply| reply.text.as_deref()),
            None
        );
        assert!(!format!("{review:?}").contains("WRONG_SOURCE_CANARY"));
    }

    #[test]
    fn mismatched_reply_entry_hides_excerpt() {
        let row = session(Some("completed"), "Review");
        let mut page = conversation_page(
            &row,
            Some(granted_access(&row)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("MISMATCHED_ENTRY_CANARY"),
                ConversationPartState::Available,
            )),
        );
        page.reply_entry.as_mut().unwrap().event_id = "other-reply".into();
        let review = review_outcome(&row, Some(&page));
        let reply = review.reply.as_ref().unwrap();
        assert_eq!(reply.state, DisclosureState::Stale);
        assert_eq!(reply.text, None);
        assert!(!format!("{review:?}").contains("MISMATCHED_ENTRY_CANARY"));
    }

    #[test]
    fn review_sections_map_conversation_parts_and_page_state() {
        let row = session(Some("completed"), "Review sections");
        let mut page = conversation_page(
            &row,
            Some(granted_access(&row)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("Authorized reply"),
                ConversationPartState::Available,
            )),
        );
        page.request = Some(part(
            ConversationPartKind::Request,
            "request-1",
            Some("Please review"),
            ConversationPartState::Available,
        ));
        page.latest_instruction = Some(part(
            ConversationPartKind::LatestInstruction,
            "instruction-1",
            Some("Focus on failures"),
            ConversationPartState::Available,
        ));
        page.truncated = true;
        page.notice = Some("Excerpts bounded".into());
        let sections = review_sections(&row, Some(&page));
        assert!(sections.selection_matches);
        assert_eq!(
            sections.request.and_then(|text| text.text),
            Some("Please review".into())
        );
        assert_eq!(
            sections.follow_up.and_then(|text| text.text),
            Some("Focus on failures".into())
        );
        assert_eq!(
            sections.reply.and_then(|text| text.text),
            Some("Authorized reply".into())
        );
        assert!(sections.truncated);
        assert_eq!(sections.notice.as_deref(), Some("Excerpts bounded"));
        assert!(sections.can_enable_replies);
        assert!(sections.can_revoke_replies);
        assert_eq!(sections.access_source.as_deref(), Some("Example"));

        page.request = Some(part(
            ConversationPartKind::LatestInstruction,
            "wrong-kind",
            Some("DO_NOT_MAP"),
            ConversationPartState::Available,
        ));
        let sections = review_sections(&row, Some(&page));
        let request = sections.request.unwrap();
        assert_eq!(request.state, DisclosureState::Unavailable);
        assert_eq!(request.text, None);
    }

    #[test]
    fn observed_outcome_projection_dedupes_failed_checks_and_reported_changes() {
        let row = session(Some("completed"), "Work");
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Failed);
        set_action(
            &mut work,
            &row,
            WorkActionKind::Verification,
            ActionResult::Failed,
            "Test check",
        );
        work.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Failed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(1),
            checks: vec![CheckFact {
                category: "tests".into(),
                result: CheckResult::Failed,
                fact: fact(&row),
            }],
            checks_truncated: false,
        });
        work.reported_changes = SummaryValue::Known(ReportedChangesSummary {
            records_total: SummaryValue::Known(1),
            added: SummaryValue::NotApplicable,
            updated: SummaryValue::NotApplicable,
            deleted: SummaryValue::NotApplicable,
            moved: SummaryValue::NotApplicable,
            reported_targets: SummaryValue::Known(2),
            records: vec![ReportedChangeFact {
                evidence: ChangeEvidence::ReportedTarget,
                added: SummaryValue::NotApplicable,
                updated: SummaryValue::NotApplicable,
                deleted: SummaryValue::NotApplicable,
                moved: SummaryValue::NotApplicable,
                files: SummaryValue::Known(2),
                fact: fact(&row),
            }],
            records_truncated: false,
        });
        let observed = ObservedOutcome::from_work_summary(&work);
        assert!(
            observed
                .changes
                .iter()
                .any(|line| line == "Reported changes to 2 files (not verified)")
        );
        assert!(observed.checks.iter().any(|line| line == "tests failed"));
        assert!(observed.failures.iter().any(|line| line == "tests failed"));
        assert!(observed.failures.iter().any(|line| line == "Agent failed"));
        assert_eq!(
            observed
                .lines()
                .iter()
                .filter(|line| line.as_str() == "tests failed")
                .count(),
            1
        );
        assert_eq!(
            observed
                .facts()
                .iter()
                .filter(|fact| fact.text == "tests failed")
                .count(),
            1
        );
    }

    #[test]
    fn grouping_sections_nest_delegated_workers_and_keep_rows_selectable() {
        let mut attention = session(Some("failed"), "Needs attention");
        attention.session_id = "attention".into();
        let mut parent = session(Some("running"), "Working parent");
        parent.session_id = "parent".into();
        let mut child = session(Some("completed"), "Delegated child");
        child.session_id = "child".into();
        child.worker_id = Some("worker-a".into());
        child.parent_session_id = Some("parent".into());
        child.relationship_kind = Some(agenturm_kernel::RelationshipKind::Delegated);
        let mut done = session(Some("completed"), "Completed");
        done.session_id = "done".into();

        let rows = vec![
            agent_outcome(&done),
            agent_outcome(&child),
            agent_outcome(&parent),
            agent_outcome(&attention),
        ];
        let sections = group_outcomes(&rows);
        assert_eq!(sections.needs_attention.len(), 1);
        assert_eq!(sections.needs_attention[0].outcome.title, "Needs attention");
        assert_eq!(sections.working.len(), 1);
        assert_eq!(sections.working[0].outcome.title, "Working parent");
        assert_eq!(sections.working[0].children.len(), 1);
        assert_eq!(
            sections.working[0].children[0].outcome.title,
            "Delegated child"
        );
        assert_eq!(sections.completed.len(), 1);
        assert_eq!(sections.completed[0].outcome.title, "Completed");

        let selectable = sections.selectable();
        assert_eq!(selectable.len(), 4);
        assert_eq!(selectable[0].outcome.title, "Needs attention");
        assert_eq!(selectable[1].outcome.title, "Working parent");
        assert!(selectable[1].has_children);
        assert_eq!(selectable[1].depth, 0);
        assert_eq!(selectable[2].outcome.title, "Delegated child");
        assert_eq!(selectable[2].depth, 1);
        assert_eq!(selectable[2].section, AgentSectionKind::Working);
        assert_eq!(
            selectable[2]
                .parent
                .map(|identity| identity.session_id.as_str()),
            Some("parent")
        );
        assert_eq!(selectable[3].section, AgentSectionKind::Completed);
        assert_eq!(sections.counts().all, 4);
        // Every outcome keeps its own identity and can be selected separately.
        assert_eq!(
            selectable[2].outcome.identity.worker_id.as_deref(),
            Some("worker-a")
        );
    }

    #[test]
    fn pinned_turn_mismatch_hides_conversation_body() {
        let mut row = session(Some("completed"), "Pinned turn");
        row.turn_id = Some("turn-1".into());
        let mut page = conversation_page(
            &row,
            Some(granted_access(&row)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("PINNED_TURN_CANARY"),
                ConversationPartState::Available,
            )),
        );
        page.anchor.turn = Some("turn-2".into());
        let review = review_outcome(&row, Some(&page));
        assert_eq!(review.turn_id.as_deref(), Some("turn-1"));
        assert!(
            review
                .reply
                .as_ref()
                .is_some_and(|reply| reply.text.is_none())
        );
        assert!(!format!("{review:?}").contains("PINNED_TURN_CANARY"));

        let identity = OutcomeIdentity::from_session(&row);
        assert!(identity.matches_anchor_turn(&page_anchor(&row), Some("turn-1")));
        assert!(!identity.matches_anchor_turn(&page.anchor, Some("turn-1")));
    }

    #[test]
    fn recorded_observed_facts_take_precedence_over_summary_fallback_per_category() {
        let mut row = session(Some("completed"), "Observed precedence");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: vec!["4 files changed (reported)".into()],
            ..Default::default()
        }));
        let mut work = work_summary(&row);
        set_outcome(&mut work, &row, OutcomeState::Completed);
        set_action(
            &mut work,
            &row,
            WorkActionKind::FileEdit,
            ActionResult::Recorded,
            "File edit reported",
        );
        work.reported_changes = SummaryValue::Known(ReportedChangesSummary {
            records_total: SummaryValue::Known(1),
            added: SummaryValue::Known(12),
            updated: SummaryValue::Unknown,
            deleted: SummaryValue::Unknown,
            moved: SummaryValue::Unknown,
            reported_targets: SummaryValue::Unknown,
            records: Vec::new(),
            records_truncated: false,
        });
        work.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Passed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(0),
            checks: vec![CheckFact {
                category: "tests".into(),
                result: CheckResult::Passed,
                fact: fact(&row),
            }],
            checks_truncated: false,
        });
        let agent = agent_outcome_with_work_summary(&row, Some(&work));
        assert_eq!(agent.observed.changes, vec!["4 files changed (reported)"]);
        assert!(
            agent
                .observed
                .checks
                .iter()
                .any(|line| line == "tests passed")
        );
        assert_eq!(agent.detail, "4 files changed (reported)");
    }

    #[test]
    fn lifecycle_newest_turn_precedence_flows_to_agent_and_review() {
        let mut row = session(Some("running"), "Newer running turn");
        row.turn_id = Some("turn-2".into());
        row.updated_at_unix_ns = 50;
        set_review_turn(&mut row, "turn-1", "interrupted", 100);
        let agent = agent_outcome(&row);
        assert_eq!(agent.condition, AgentCondition::Working);
        assert_eq!(agent.status_label, "Working");
        assert_eq!(agent.attention_reason, None);
        assert_eq!(agent.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(
            agent.next_action.as_ref().map(|action| action.intent),
            Some(ActionIntent::OpenActivity)
        );
        assert_agent_review_agree(&row, None);
        let review = review_outcome(&row, None);
        assert!(review.needs_attention.is_empty());

        // A pending request belonging to an older turn never waits on the
        // newer running turn.
        let mut older_request = session(Some("running"), "Newer running turn");
        older_request.turn_id = Some("turn-2".into());
        older_request.updated_at_unix_ns = 50;
        push_request(
            &mut older_request,
            Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            Some("turn-1"),
            60,
            "Older turn approval",
        );
        let agent = agent_outcome(&older_request);
        assert_eq!(agent.condition, AgentCondition::Working);
        assert_eq!(agent.status_label, "Working");
        assert_eq!(agent.attention_reason, None);
        assert_agent_review_agree(&older_request, None);

        // A newer terminal review turn for the same turn supersedes a stale
        // running row and surfaces the lifecycle failure attention.
        let mut terminal = session(Some("running"), "Same turn failure");
        terminal.turn_id = Some("turn-1".into());
        terminal.updated_at_unix_ns = 10;
        set_review_turn(&mut terminal, "turn-1", "failed", 20);
        let agent = agent_outcome(&terminal);
        assert_eq!(agent.condition, AgentCondition::NeedsAttention);
        assert_eq!(agent.status_label, "Failed");
        assert_eq!(agent.kind, OutcomeKind::Failure);
        let reason = agent.attention_reason.as_deref().unwrap_or_default();
        assert!(
            reason.to_ascii_lowercase().contains("failed"),
            "expected recorded failure attention, got {reason:?}"
        );
        assert_eq!(reason, "Turn failed");
        let action = agent.next_action.as_ref().unwrap();
        assert_eq!(action.label, "Inspect the failed turn's evidence");
        assert_eq!(action.key, Some('s'));
        assert_eq!(action.intent, ActionIntent::InspectEvidence);
        assert_agent_review_agree(&terminal, None);
    }

    #[test]
    fn lifecycle_wait_subtypes_flow_with_distinct_status_and_actions() {
        let cases = [
            (
                Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
                "Waiting for deployment permission",
                "Approval",
                "Approve or deny the request in the agent terminal",
                "deployment permission",
                Some(OutcomeKind::Approval),
            ),
            (
                Some(agenturm_kernel::native_review::NativeRequestKind::UserInput),
                "Choose the rollout target",
                "Input",
                "Answer the request in the agent terminal",
                "rollout target",
                None,
            ),
            (
                None,
                "Recorded question",
                "Waiting",
                "Respond to the pending request in the agent terminal",
                "Recorded question",
                None,
            ),
        ];
        for (kind, reason, status, action_label, contains, expected_kind) in cases {
            let mut row = session(Some("running"), "Wait subtype");
            row.turn_id = Some("turn-1".into());
            row.updated_at_unix_ns = 10;
            push_request(&mut row, kind, Some("turn-1"), 20, reason);
            let agent = agent_outcome(&row);
            assert_eq!(agent.condition, AgentCondition::NeedsAttention);
            assert_eq!(agent.status_label, status);
            if let Some(expected) = expected_kind {
                assert_eq!(agent.kind, expected);
            }
            assert!(
                agent
                    .attention_reason
                    .as_deref()
                    .unwrap_or_default()
                    .contains(contains),
                "{agent:?}"
            );
            let action = agent.next_action.as_ref().expect("wait action");
            assert_eq!(action.label, action_label);
            assert_eq!(action.key, None);
            assert_eq!(action.intent, ActionIntent::InspectAccess);
            assert_agent_review_agree(&row, None);
        }

        // Wait refinement also applies to a paused run; terminal runs do not.
        let mut paused = session(Some("paused"), "Paused with approval");
        paused.turn_id = Some("turn-1".into());
        push_request(
            &mut paused,
            Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            Some("turn-1"),
            20,
            "Synthetic approval",
        );
        let agent = agent_outcome(&paused);
        assert_eq!(agent.condition, AgentCondition::NeedsAttention);
        assert_eq!(agent.status_label, "Approval");
        assert_eq!(agent.kind, OutcomeKind::Approval);
        assert_agent_review_agree(&paused, None);
    }

    #[test]
    fn lifecycle_completed_turn_is_completed_not_waiting() {
        let mut row = session(Some("completed"), "Completed despite old approval");
        row.turn_id = Some("turn-1".into());
        push_request(
            &mut row,
            Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            Some("turn-1"),
            50,
            "Old approval remains listed",
        );
        let agent = agent_outcome(&row);
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.status_label, "Completed");
        assert_eq!(agent.attention_reason, None);
        assert!(agent.observed.failures.is_empty());
        assert_eq!(
            agent.next_action.as_ref().map(|action| action.intent),
            Some(ActionIntent::ReadReply)
        );
        assert_agent_review_agree(&row, None);
        let review = review_outcome(&row, None);
        assert!(review.needs_attention.is_empty());

        // A pending request carried only by WorkSummary also cannot rewrite a
        // recorded terminal turn into a wait.
        let mut terminal = session(Some("completed"), "Completed with summary request");
        terminal.turn_id = Some("turn-1".into());
        let mut work = work_summary(&terminal);
        set_outcome(&mut work, &terminal, OutcomeState::Completed);
        work.pending_request = SummaryValue::Known(PendingRequestSummary {
            kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            reason: PendingRequestReason::Approval,
            seen: Some(false),
            fact: fact(&terminal),
        });
        let agent = agent_outcome_with_work_summary(&terminal, Some(&work));
        assert_eq!(agent.condition, AgentCondition::Completed);
        assert_eq!(agent.status_label, "Completed");
        assert_eq!(agent.attention_reason, None);
        assert_agent_review_agree(&terminal, Some(&work));
    }

    #[test]
    fn lifecycle_collector_conditions_stay_separate_from_agent_attention() {
        let row = session(Some("running"), "Collector limited");
        let baseline = agent_outcome(&row);
        assert_eq!(baseline.condition, AgentCondition::Working);
        assert_eq!(baseline.attention_reason, None);

        let mut limited = row.clone();
        limited.pending_status_known = false;
        assert_eq!(agent_outcome(&limited), baseline);
        assert_eq!(review_outcome(&limited, None), review_outcome(&row, None));

        for collection in [
            CollectionSignals {
                collector_delayed: true,
                ..CollectionSignals::default()
            },
            CollectionSignals {
                collector_backlog: true,
                ..CollectionSignals::default()
            },
            CollectionSignals {
                page_truncated: true,
                collection_truncated: true,
                ..CollectionSignals::default()
            },
        ] {
            let inputs = OutcomeInputs::default();
            assert_eq!(
                agent_outcome_with_collection(&row, inputs, collection),
                baseline
            );
            assert_eq!(
                review_outcome_with_collection(&row, None, inputs, collection),
                review_outcome(&row, None)
            );
        }
    }

    #[test]
    fn lifecycle_worker_failure_attention_keeps_parent_working_state() {
        let mut row = session(Some("running"), "Parent with failed worker");
        row.turn_id = Some("turn-2".into());
        row.updated_at_unix_ns = 50;
        row.worker_failures.push(crate::WorkerOutcome {
            worker_id: "worker-1".into(),
            turn_id: Some("worker-turn-1".into()),
            state: "interrupted".into(),
            reason: Some("Synthetic worker stop".into()),
        });
        let agent = agent_outcome(&row);
        assert_eq!(agent.condition, AgentCondition::NeedsAttention);
        assert_eq!(agent.status_label, "Working");
        assert_eq!(agent.kind, OutcomeKind::Failure);
        let reason = agent.attention_reason.as_deref().unwrap_or_default();
        assert!(reason.contains("Delegated worker interrupted"), "{reason}");
        assert!(reason.contains("Synthetic worker stop"), "{reason}");
        let action = agent.next_action.as_ref().expect("worker action");
        assert_eq!(action.label, "Inspect the delegated worker failure");
        assert_eq!(action.key, Some('s'));
        assert_eq!(action.intent, ActionIntent::InspectEvidence);
        assert_agent_review_agree(&row, None);
        let review = review_outcome(&row, None);
        assert_eq!(
            review
                .needs_attention
                .first()
                .map(|item| item.reason.as_str()),
            Some(reason)
        );
    }

    #[test]
    fn outcome_projection_does_not_mutate_recorded_session() {
        let mut row = session(Some("completed"), "Immutable");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: vec!["1 file changed".into()],
            ..Default::default()
        }));
        let before = row.clone();
        let _ = agent_outcome(&row);
        let _ = review_outcome(&row, None);
        assert_eq!(row, before);
    }
}
