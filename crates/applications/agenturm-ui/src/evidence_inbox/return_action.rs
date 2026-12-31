//! Pure return-action boundary for the evidence inbox.
//!
//! One resolver turns the selected exact owner and a typed on-demand route
//! result into both the ordinary display hint and the single explicit dispatch
//! intent. There is no render-time side effect: this module never focuses a
//! terminal, writes the clipboard, executes a command or spawns a process.
//! Resume text is only ever exposed as a copy-only fallback for an exact main
//! owner, and its debug representation is withheld.
//!
//! The app's `decision_dispatch` maps the authoritative ER-05 decision into a
//! [`ReturnResolution`] and calls [`resolve_return_action`] for display and
//! confirmation. Fallbacks always carry safe, recorded evidence from the
//! selected row so an unavailable route still gives the operator a next step.

use super::decision_navigation::{DecisionNavigation, DecisionPlace};
use super::model::{InboxItem, InboxNativeReturn, InboxOwnerKey};
use super::state::InboxView;

const NO_RESOLUTION_MESSAGE: &str = "Native return has not been checked for this run.";
const NO_EXACT_OWNER_MESSAGE: &str =
    "This row has no exact session owner; no native return action is available.";
const WORKER_MESSAGE: &str = "This run belongs to a worker; no native terminal route is available.";
const OWNER_CHANGED_MESSAGE: &str =
    "The selected owner changed before the return action was confirmed.";
const INVALID_COPY_MESSAGE: &str = "No reviewed resume command is available for this exact run.";
const VERIFIED_TARGET_DETAIL: &str = "Verified unique live terminal target.";
const COPY_FALLBACK_DETAIL: &str = "Copy the reviewed resume command only; Agenturm never runs it.";

const LOCATE_LABEL: &str = "Return to the agent";
const COPY_LABEL: &str = "Copy resume command";
const FALLBACK_LABEL: &str = "Review recorded evidence";

/// Closed action shapes offered for one exact owner. At most one is offered at
/// a time: either a verified live locate, a copy-only reviewed resume fallback,
/// or an evidence-backed fallback with no dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReturnActionKind {
    Locate,
    CopyReviewedResume,
    Fallback,
}

/// Operator-facing hint derived by the same resolver that produces the
/// dispatch intent. Ordinary views render these fields; never raw IDs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReturnActionHint {
    pub label: &'static str,
    pub detail: &'static str,
    pub kind: ReturnActionKind,
    pub dispatchable: bool,
}

/// Safe recorded evidence carried by every return action, including
/// fallbacks. Every field comes from the selected row's ordinary display
/// labels, never raw identifiers, paths, commands or payloads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReturnEvidence {
    pub task: String,
    pub owner: String,
    pub reason: String,
    pub latest_fact: String,
    pub recorded_time: String,
}

impl ReturnEvidence {
    pub fn from_item(item: &InboxItem) -> Self {
        Self {
            task: item.task.clone(),
            owner: item.owner.clone(),
            reason: item.reason.clone(),
            latest_fact: item.latest_fact.summary.clone(),
            recorded_time: item.human_time.clone(),
        }
    }

    /// Compact safe lines for a fallback panel or inspector detail.
    pub fn lines(&self) -> Vec<String> {
        vec![
            format!("Task: {}", self.task),
            format!("Owner: {}", self.owner),
            format!("Reason: {}", self.reason),
            format!("Latest fact: {}", self.latest_fact),
            format!("Recorded: {}", self.recorded_time),
        ]
    }

    /// True when there is a recorded reason or latest fact to explain a
    /// fallback. A completely empty row is not meaningful evidence.
    pub fn is_meaningful(&self) -> bool {
        !self.reason.trim().is_empty() || !self.latest_fact.trim().is_empty()
    }
}

/// Reviewed copy-only resume text. Debug and equality helpers never print the
/// command or the recorded session identifier.
#[derive(Clone, Eq, PartialEq)]
struct ReviewedResumeText(String);

impl std::fmt::Debug for ReviewedResumeText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReviewedResumeText(<withheld>)")
    }
}

/// Typed result of an on-demand native-return resolution for one exact owner.
/// Constructed by the app from `workflow_route::decision_return`; ordinary
/// rendering and dispatch both consume it through [`resolve_return_action`].
#[derive(Clone, Eq, PartialEq)]
pub struct ReturnResolution {
    owner: Option<InboxOwnerKey>,
    native_return: InboxNativeReturn,
    message: &'static str,
    reviewed_command: Option<ReviewedResumeText>,
}

impl ReturnResolution {
    pub fn new(
        owner: Option<InboxOwnerKey>,
        native_return: InboxNativeReturn,
        message: &'static str,
        reviewed_command: Option<&str>,
    ) -> Self {
        Self {
            owner,
            native_return,
            message,
            reviewed_command: reviewed_command
                .map(|command| ReviewedResumeText(command.to_owned())),
        }
    }

    pub fn owner(&self) -> Option<&InboxOwnerKey> {
        self.owner.as_ref()
    }

    pub fn native_return(&self) -> &InboxNativeReturn {
        &self.native_return
    }

    pub fn message(&self) -> &'static str {
        self.message
    }
}

impl std::fmt::Debug for ReturnResolution {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReturnResolution")
            .field("native_return", &self.native_return)
            .field("message", &self.message)
            .field("has_reviewed_command", &self.reviewed_command.is_some())
            .finish_non_exhaustive()
    }
}

/// One resolved return action. The display hint and the explicit dispatch
/// fields are produced together and cannot disagree.
#[derive(Clone, Eq, PartialEq)]
pub struct ReturnAction {
    owner: Option<InboxOwnerKey>,
    native_return: InboxNativeReturn,
    kind: ReturnActionKind,
    hint: ReturnActionHint,
    evidence: ReturnEvidence,
    copy_command: Option<ReviewedResumeText>,
    fallback: Option<&'static str>,
}

impl ReturnAction {
    pub fn kind(&self) -> ReturnActionKind {
        self.kind
    }

    pub fn hint(&self) -> &ReturnActionHint {
        &self.hint
    }

    pub fn evidence(&self) -> &ReturnEvidence {
        &self.evidence
    }

    pub fn native_return(&self) -> &InboxNativeReturn {
        &self.native_return
    }

    /// Exact owner identity for dispatch. Never render this value directly.
    pub fn owner(&self) -> Option<&InboxOwnerKey> {
        self.owner.as_ref()
    }

    /// Meaningful fallback message when no native action is offered.
    pub fn fallback_message(&self) -> Option<&'static str> {
        self.fallback
    }

    pub fn is_dispatchable(&self) -> bool {
        self.fallback.is_none()
            && matches!(
                self.kind,
                ReturnActionKind::Locate | ReturnActionKind::CopyReviewedResume
            )
    }

    pub fn offers_locate(&self) -> bool {
        self.is_dispatchable() && self.kind == ReturnActionKind::Locate && self.owner.is_some()
    }

    pub fn offers_copy_fallback(&self) -> bool {
        self.is_dispatchable()
            && self.kind == ReturnActionKind::CopyReviewedResume
            && self.owner.is_some()
            && self.copy_command.is_some()
    }

    /// Reviewed resume text is exposed only for a validated copy-only action.
    /// Callers must copy it explicitly and never execute it.
    pub fn reviewed_resume_command(&self) -> Option<&str> {
        if self.offers_copy_fallback() {
            self.copy_command.as_ref().map(|command| command.0.as_str())
        } else {
            None
        }
    }
}

impl std::fmt::Debug for ReturnAction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReturnAction")
            .field("kind", &self.kind)
            .field("hint", &self.hint)
            .field("evidence", &self.evidence)
            .field("native_return", &self.native_return)
            .field("fallback", &self.fallback)
            .finish_non_exhaustive()
    }
}

/// Resolve one selected row and an optional on-demand resolution into the
/// single ordinary hint and dispatch intent. This function is pure: it never
/// focuses, writes the clipboard, executes or probes anything.
pub fn resolve_return_action(
    item: &InboxItem,
    resolution: Option<&ReturnResolution>,
) -> ReturnAction {
    let evidence = ReturnEvidence::from_item(item);
    let worker_scope = item.scope.worker_id.is_some();
    let item_owner = item_owner_key(item);

    if worker_scope {
        return fallback_action(
            item_owner,
            InboxNativeReturn::UnsupportedWorker,
            WORKER_MESSAGE,
            evidence,
        );
    }
    let Some(owner) = item_owner else {
        return fallback_action(
            None,
            resolution
                .map(|resolution| resolution.native_return.clone())
                .unwrap_or(InboxNativeReturn::Unknown),
            NO_EXACT_OWNER_MESSAGE,
            evidence,
        );
    };
    let Some(resolution) = resolution else {
        return fallback_action(
            Some(owner),
            InboxNativeReturn::Unknown,
            NO_RESOLUTION_MESSAGE,
            evidence,
        );
    };
    // A resolution captured for a different exact owner can never be shown or
    // dispatched for the current selection, even if the row title matches.
    if resolution.owner.as_ref() != Some(&owner) {
        return fallback_action(
            Some(owner),
            resolution.native_return.clone(),
            OWNER_CHANGED_MESSAGE,
            evidence,
        );
    }
    let message = if resolution.message.is_empty() {
        default_message(&resolution.native_return)
    } else {
        resolution.message
    };
    match &resolution.native_return {
        InboxNativeReturn::VerifiedLiveTarget => ReturnAction {
            owner: Some(owner),
            native_return: InboxNativeReturn::VerifiedLiveTarget,
            kind: ReturnActionKind::Locate,
            hint: ReturnActionHint {
                label: LOCATE_LABEL,
                detail: if message.is_empty() {
                    VERIFIED_TARGET_DETAIL
                } else {
                    message
                },
                kind: ReturnActionKind::Locate,
                dispatchable: true,
            },
            evidence,
            copy_command: None,
            fallback: None,
        },
        InboxNativeReturn::SafeResumeCopyFallback
        | InboxNativeReturn::UnavailablePlatform {
            copy_fallback: true,
        } => {
            let command = resolution
                .reviewed_command
                .as_ref()
                .map(|command| command.0.as_str());
            match command {
                Some(command) if reviewed_resume_command_is_safe(&owner, command) => ReturnAction {
                    owner: Some(owner),
                    native_return: resolution.native_return.clone(),
                    kind: ReturnActionKind::CopyReviewedResume,
                    hint: ReturnActionHint {
                        label: COPY_LABEL,
                        detail: if message.is_empty() {
                            COPY_FALLBACK_DETAIL
                        } else {
                            message
                        },
                        kind: ReturnActionKind::CopyReviewedResume,
                        dispatchable: true,
                    },
                    evidence,
                    copy_command: Some(ReviewedResumeText(command.to_owned())),
                    fallback: None,
                },
                _ => fallback_action(
                    Some(owner),
                    resolution.native_return.clone(),
                    INVALID_COPY_MESSAGE,
                    evidence,
                ),
            }
        }
        other => fallback_action(
            Some(owner),
            other.clone(),
            if message.is_empty() {
                default_message(other)
            } else {
                message
            },
            evidence,
        ),
    }
}

/// True only for the reviewed copy-only resume forms for the exact main owner:
/// `codex resume <session>` or `claude --resume <session>`. The session must
/// be safe and exactly the owner's recorded session.
pub fn reviewed_resume_command_is_safe(owner: &InboxOwnerKey, command: &str) -> bool {
    if owner.worker_id.is_some() || !safe_session_identifier(&owner.session_id) {
        return false;
    }
    let session = command
        .strip_prefix("codex resume ")
        .or_else(|| command.strip_prefix("claude --resume "));
    session.is_some_and(|session| session == owner.session_id && safe_session_identifier(session))
}

fn safe_session_identifier(session: &str) -> bool {
    session.len() <= 200
        && session
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn item_owner_key(item: &InboxItem) -> Option<InboxOwnerKey> {
    let session_id = item.scope.session_id.as_ref()?;
    Some(InboxOwnerKey::new(
        item.scope.source_id.as_str(),
        session_id.clone(),
        item.scope.worker_id.as_deref(),
    ))
}

fn default_message(native_return: &InboxNativeReturn) -> &'static str {
    match native_return {
        InboxNativeReturn::VerifiedLiveTarget => VERIFIED_TARGET_DETAIL,
        InboxNativeReturn::SafeResumeCopyFallback => COPY_FALLBACK_DETAIL,
        other => other
            .limitation_note()
            .unwrap_or("No native return action is available."),
    }
}

fn fallback_action(
    owner: Option<InboxOwnerKey>,
    native_return: InboxNativeReturn,
    message: &'static str,
    evidence: ReturnEvidence,
) -> ReturnAction {
    ReturnAction {
        owner,
        native_return,
        kind: ReturnActionKind::Fallback,
        hint: ReturnActionHint {
            label: FALLBACK_LABEL,
            detail: message,
            kind: ReturnActionKind::Fallback,
            dispatchable: false,
        },
        evidence,
        copy_command: None,
        fallback: Some(message),
    }
}

/// Selection saved before an explicit native action and restored when the
/// operator returns to the inbox. The exact owner, candidate, filter, view,
/// scroll and frozen order come from the existing decision navigation return
/// stack; no label or session-only guess is used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReturnSelection {
    place: DecisionPlace,
    pushed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReturnRestore {
    /// The exact owner (and candidate, or its same-owner replacement) is
    /// selected again.
    Restored,
    /// The captured selection no longer exists; the inbox kept a safe
    /// replacement row and the notice explains the change.
    OwnerUnavailable { notice: Option<String> },
    /// Nothing is selected after returning.
    NoSelection,
}

impl ReturnSelection {
    /// Capture the exact place before an explicit action. Inside the inspector
    /// this pushes the existing navigation return frame; from the queue it
    /// records the public place fields without inventing a view change.
    pub fn capture(navigation: &mut DecisionNavigation) -> Self {
        if navigation.view() == InboxView::Inspector {
            let place = navigation.remember_place();
            return Self {
                place,
                pushed: true,
            };
        }
        let place = DecisionPlace {
            view: navigation.view(),
            focus: navigation.focus(),
            selected: navigation.selected_id().cloned(),
            selected_owner: navigation.selected_owner().cloned(),
            filter: navigation.filter(),
            scroll: navigation.scroll(),
            detail_scroll: navigation.detail_scroll(),
            show_references: navigation.show_references(),
            order: navigation.frozen_order().to_vec(),
            snapshot_id: navigation.selected_item().and_then(|item| item.snapshot_id),
        };
        Self {
            place,
            pushed: false,
        }
    }

    /// Restore the saved selection when the operator returns from the action.
    /// Uses the navigation return stack for inspector origins and falls back
    /// to exact owner/candidate restoration from the queue otherwise.
    pub fn restore(self, navigation: &mut DecisionNavigation) -> ReturnRestore {
        if self.pushed
            && navigation.view() == InboxView::Inspector
            && navigation.return_stack().last() == Some(&self.place)
        {
            navigation.back();
            return self.outcome(navigation);
        }
        navigation.set_filter(self.place.filter);
        if let Some(selected) = &self.place.selected
            && navigation.select_id(selected)
        {
            return self.outcome(navigation);
        }
        if let Some(owner) = &self.place.selected_owner
            && navigation.select_owner(owner)
        {
            return self.outcome(navigation);
        }
        self.outcome(navigation)
    }

    fn outcome(&self, navigation: &DecisionNavigation) -> ReturnRestore {
        let owner_matches = navigation.selected_owner() == self.place.selected_owner.as_ref();
        let selection_matches = navigation.selected_id() == self.place.selected.as_ref();
        if owner_matches && (selection_matches || self.place.selected_owner.is_some()) {
            return ReturnRestore::Restored;
        }
        if self.place.selected.is_none()
            && self.place.selected_owner.is_none()
            && navigation.selected_id().is_none()
        {
            return ReturnRestore::Restored;
        }
        if navigation.selected_id().is_none() && navigation.selected_owner().is_none() {
            return ReturnRestore::NoSelection;
        }
        ReturnRestore::OwnerUnavailable {
            notice: navigation.notice().map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::evidence_contracts::{CaptureCoverage, CaptureScope, CaptureState};
    use agenturm_kernel::exception_candidates::{
        ExceptionCandidateId, ExceptionCategory, ExceptionIdentityAnchor, ExceptionKind,
        ExceptionScope, reduce_exception_candidates,
    };
    use agenturm_kernel::native_review::NativeRequestKind;
    use agenturm_kernel::work_summary::{
        CoverageReason, CoverageState, EvidenceCoverage, FactRef, PendingRequestReason,
        PendingRequestSummary, SourceSessionKey, SourceSessionSummary, SummaryValue, TurnWorkerKey,
        WorkSummary, WorkSummaryScope,
    };
    use crossterm::event::KeyCode;

    use super::super::decision_navigation::DecisionNavigation;
    use super::super::model::{
        InboxAction, InboxActionKind, InboxActionTarget, InboxCatalog, InboxFact, InboxOwner,
        InboxQueue, InboxRouteLookup,
    };
    use super::super::state::{InboxEvent, InboxFilter};

    const RAW_SOURCE: &str = "harness.fixture";
    const RAW_SESSION: &str = "secret-session-9c1f";
    const RAW_WORKER: &str = "secret-worker-7a2b";
    const CANARY: &str = "private-payload-canary";

    fn scope(
        source: &str,
        session: Option<&str>,
        worker: Option<&str>,
        turn: Option<&str>,
    ) -> ExceptionScope {
        ExceptionScope {
            source_id: ExtensionId::parse(source).unwrap(),
            session_id: session.map(str::to_owned),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
        }
    }

    fn owner(source: &str, session: &str, worker: Option<&str>) -> InboxOwnerKey {
        InboxOwnerKey::new(source, session, worker)
    }

    fn item_for(scope: &ExceptionScope) -> InboxItem {
        let event = "pending-event";
        let fact_ref = FactRef {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
            operation_id: None,
            event_id: event.into(),
            revision: 0,
            observed_at_unix_ns: Some(1_798_621_200_000_000_000),
            snapshot_id: Some(ReadSnapshot::from(7)),
        };
        InboxItem {
            id: ExceptionCandidateId {
                category: ExceptionCategory::NeedsResponse,
                kind: ExceptionKind::PendingRequest,
                scope: scope.clone(),
                anchor: ExceptionIdentityAnchor::Fact {
                    event_id: event.into(),
                    revision: 0,
                },
            },
            category: ExceptionCategory::NeedsResponse,
            kind: ExceptionKind::PendingRequest,
            scope: scope.clone(),
            task: "Payments retry".into(),
            owner: "payments · Codex".into(),
            reason: "Waiting for approval".into(),
            latest_fact: InboxFact {
                kind: agenturm_kernel::evidence_contracts::EvidenceReferenceKind::Request,
                role: agenturm_kernel::evidence_contracts::EvidenceReferenceRole::Primary,
                summary: "Approval request awaiting response".into(),
                fact: Some(fact_ref),
                observed_at_unix_ns: Some(1_798_621_200_000_000_000),
                human_time: "2026-12-30 09:00:00".into(),
            },
            action: InboxAction {
                kind: InboxActionKind::InspectRequest,
                label: "Read the request".into(),
                target: InboxActionTarget::Request {
                    scope: scope.clone(),
                    fact: None,
                },
                copy_only: false,
                recheck_before_handoff: false,
            },
            notes: Vec::new(),
            route_note: None,
            human_time: "2026-12-30 09:00:00".into(),
            observed_at_unix_ns: Some(1_798_621_200_000_000_000),
            snapshot_id: Some(ReadSnapshot::from(7)),
            coverage_partial: false,
            evidence_truncated: false,
            evidence: Vec::new(),
            technical_references: Vec::new(),
            native_return: InboxNativeReturn::Unknown,
        }
    }

    fn resolution(
        owner: Option<InboxOwnerKey>,
        native_return: InboxNativeReturn,
        message: &'static str,
        command: Option<&str>,
    ) -> ReturnResolution {
        ReturnResolution::new(owner, native_return, message, command)
    }

    fn assert_safe_surface(action: &ReturnAction, raw: &[&str]) {
        let mut surface = format!(
            "{action:?} {} {}",
            action.hint().label,
            action.hint().detail
        );
        for line in action.evidence().lines() {
            surface.push('\n');
            surface.push_str(&line);
        }
        if let Some(command) = action.reviewed_resume_command() {
            // The explicit copy-only command is intentionally available only
            // through its dedicated accessor, never through debug/hint/evidence.
            surface.push_str(" <command accessible only for explicit copy>");
            assert!(
                command.starts_with("codex resume ") || command.starts_with("claude --resume ")
            );
        }
        for needle in raw {
            assert!(
                !surface.contains(needle),
                "safe surface leaked {needle:?}: {surface}"
            );
        }
    }

    #[test]
    fn return_action_resolver_offers_one_explicit_action_and_withholds_private_text() {
        let selected = scope(RAW_SOURCE, Some(RAW_SESSION), None, Some("turn-a"));
        let item = item_for(&selected);
        let exact = owner(RAW_SOURCE, RAW_SESSION, None);

        let locate = resolution(
            Some(exact.clone()),
            InboxNativeReturn::VerifiedLiveTarget,
            "Verified unique live tmux target.",
            None,
        );
        let action = resolve_return_action(&item, Some(&locate));
        assert_eq!(action.kind(), ReturnActionKind::Locate);
        assert!(action.offers_locate());
        assert!(!action.offers_copy_fallback());
        assert!(action.is_dispatchable());
        assert_eq!(action.owner(), Some(&exact));
        assert_eq!(action.hint().label, LOCATE_LABEL);
        assert_eq!(action.hint().kind, ReturnActionKind::Locate);
        assert!(action.hint().dispatchable);
        assert_eq!(action.fallback_message(), None);
        assert!(action.reviewed_resume_command().is_none());
        assert!(action.evidence().is_meaningful());
        assert_eq!(action.evidence().task, "Payments retry");
        assert_eq!(action.evidence().reason, "Waiting for approval");
        assert_eq!(
            action.evidence().latest_fact,
            "Approval request awaiting response"
        );
        assert_eq!(action.evidence().recorded_time, "2026-12-30 09:00:00");
        assert_safe_surface(&action, &[RAW_SESSION, RAW_SOURCE, CANARY]);
        // Resolution/intent are reproducible and pure; calling the resolver
        // again returns the same single action without side effects.
        assert_eq!(action, resolve_return_action(&item, Some(&locate)));

        // A supplied command is never exposed for a live locate.
        let locate_with_stray_command = resolution(
            Some(exact.clone()),
            InboxNativeReturn::VerifiedLiveTarget,
            "Verified unique live tmux target.",
            Some("codex resume secret-session-9c1f"),
        );
        let action = resolve_return_action(&item, Some(&locate_with_stray_command));
        assert!(action.offers_locate());
        assert!(action.reviewed_resume_command().is_none());

        let copy = resolution(
            Some(exact.clone()),
            InboxNativeReturn::SafeResumeCopyFallback,
            "No unique live tmux pane was verified; only a safe copy is offered.",
            Some("codex resume secret-session-9c1f"),
        );
        let action = resolve_return_action(&item, Some(&copy));
        assert_eq!(action.kind(), ReturnActionKind::CopyReviewedResume);
        assert!(!action.offers_locate());
        assert!(action.offers_copy_fallback());
        assert_eq!(action.hint().label, COPY_LABEL);
        assert!(action.hint().detail.contains("copy"));
        assert_eq!(
            action.reviewed_resume_command(),
            Some("codex resume secret-session-9c1f")
        );
        assert_safe_surface(&action, &[RAW_SESSION, RAW_SOURCE, CANARY]);
        let debug = format!("{action:?}");
        assert!(!debug.contains("codex resume"));
        assert!(!debug.contains("secret-session-9c1f"));

        // The copy fallback has exactly one dispatch shape and never locates.
        assert_eq!(action.kind(), ReturnActionKind::CopyReviewedResume);
    }

    #[test]
    fn return_action_rejects_unsafe_or_mismatched_resume_copy_text() {
        let selected = scope(RAW_SOURCE, Some(RAW_SESSION), None, None);
        let item = item_for(&selected);
        let exact = owner(RAW_SOURCE, RAW_SESSION, None);
        for invalid in [
            "codex resume other-session",
            "codex resume secret-session-9c1f --extra",
            "codex resume secret-session-9c1f; pwd",
            "codex resume secret-session-9c1f\nnext",
            "claude --resume secret-session-9c1f --dangerously-skip-permissions",
            "sh -c 'codex resume secret-session-9c1f'",
            "codex resume",
            "",
        ] {
            let copy = resolution(
                Some(exact.clone()),
                InboxNativeReturn::SafeResumeCopyFallback,
                "No unique live tmux pane was verified; only a safe copy is offered.",
                Some(invalid),
            );
            let action = resolve_return_action(&item, Some(&copy));
            assert_eq!(action.kind(), ReturnActionKind::Fallback, "{invalid:?}");
            assert!(!action.is_dispatchable());
            assert!(action.reviewed_resume_command().is_none());
            assert_eq!(action.fallback_message(), Some(INVALID_COPY_MESSAGE));
            assert!(action.evidence().is_meaningful());
        }
        // A missing command is likewise an evidence-backed fallback.
        let missing = resolution(
            Some(exact.clone()),
            InboxNativeReturn::SafeResumeCopyFallback,
            "No unique live tmux pane was verified; only a safe copy is offered.",
            None,
        );
        let action = resolve_return_action(&item, Some(&missing));
        assert!(!action.is_dispatchable());
        assert_eq!(action.fallback_message(), Some(INVALID_COPY_MESSAGE));

        // Platform-unavailable copy fallback uses the same validation.
        let platform_copy = resolution(
            Some(exact.clone()),
            InboxNativeReturn::UnavailablePlatform {
                copy_fallback: true,
            },
            "Live terminal routing is unavailable; only a safe resume copy is offered.",
            Some("claude --resume secret-session-9c1f"),
        );
        let action = resolve_return_action(&item, Some(&platform_copy));
        assert!(action.offers_copy_fallback());
        assert_eq!(
            action.reviewed_resume_command(),
            Some("claude --resume secret-session-9c1f")
        );
        let platform_no_copy = resolution(
            Some(exact),
            InboxNativeReturn::UnavailablePlatform {
                copy_fallback: false,
            },
            "Live terminal routing is unavailable; no terminal was selected.",
            Some("codex resume secret-session-9c1f"),
        );
        let action = resolve_return_action(&item, Some(&platform_no_copy));
        assert!(!action.is_dispatchable());
        assert!(action.reviewed_resume_command().is_none());
        assert!(action.fallback_message().is_some());
    }

    #[test]
    fn return_action_falls_back_with_evidence_for_worker_owner_change_and_unverified_routes() {
        let selected = scope(RAW_SOURCE, Some(RAW_SESSION), None, Some("turn-a"));
        let item = item_for(&selected);
        let exact = owner(RAW_SOURCE, RAW_SESSION, None);

        // No resolution yet: explicit safe fallback, never a guessed action.
        let action = resolve_return_action(&item, None);
        assert_eq!(action.kind(), ReturnActionKind::Fallback);
        assert!(!action.is_dispatchable());
        assert_eq!(action.fallback_message(), Some(NO_RESOLUTION_MESSAGE));
        assert!(action.evidence().is_meaningful());

        // Worker rows never inherit a main-session route, even if a resolution
        // claiming a verified target was supplied.
        let worker_scope = scope(RAW_SOURCE, Some(RAW_SESSION), Some(RAW_WORKER), None);
        let worker_item = item_for(&worker_scope);
        let claimed_main = resolution(
            Some(owner(RAW_SOURCE, RAW_SESSION, None)),
            InboxNativeReturn::VerifiedLiveTarget,
            "Verified unique live tmux target.",
            None,
        );
        let action = resolve_return_action(&worker_item, Some(&claimed_main));
        assert_eq!(action.kind(), ReturnActionKind::Fallback);
        assert!(!action.is_dispatchable());
        assert_eq!(action.fallback_message(), Some(WORKER_MESSAGE));
        assert_eq!(
            action.native_return(),
            &InboxNativeReturn::UnsupportedWorker
        );
        assert!(action.evidence().is_meaningful());
        assert_safe_surface(&action, &[RAW_SESSION, RAW_WORKER]);

        // A source collection row has no exact owner and no action.
        let source_scope = scope(RAW_SOURCE, None, None, None);
        let source_item = item_for(&source_scope);
        let action = resolve_return_action(&source_item, Some(&claimed_main));
        assert!(!action.is_dispatchable());
        assert_eq!(action.fallback_message(), Some(NO_EXACT_OWNER_MESSAGE));

        // A resolution for another exact owner (source or worker changed) is
        // rejected without offering any action.
        let changed_source = resolution(
            Some(owner("harness.other", RAW_SESSION, None)),
            InboxNativeReturn::VerifiedLiveTarget,
            "Verified unique live tmux target.",
            None,
        );
        let action = resolve_return_action(&item, Some(&changed_source));
        assert!(!action.is_dispatchable());
        assert_eq!(action.fallback_message(), Some(OWNER_CHANGED_MESSAGE));
        assert!(action.evidence().is_meaningful());

        // Each explicit unavailable route keeps its own message and evidence.
        for (route, message) in [
            (
                InboxNativeReturn::Unknown,
                "No live terminal route was verified.",
            ),
            (
                InboxNativeReturn::AmbiguousTarget { candidates: 2 },
                "Multiple live terminal targets matched; no terminal was selected.",
            ),
            (
                InboxNativeReturn::UnsupportedSource,
                "The native terminal route could not be verified for this source.",
            ),
            (
                InboxNativeReturn::StaleEvidence {
                    target_vanished: true,
                    copy_fallback: false,
                },
                "The verified terminal target vanished; no terminal was selected.",
            ),
        ] {
            let unavailable = resolution(Some(exact.clone()), route, message, None);
            let action = resolve_return_action(&item, Some(&unavailable));
            assert_eq!(action.kind(), ReturnActionKind::Fallback);
            assert!(!action.is_dispatchable());
            assert_eq!(action.fallback_message(), Some(message));
            assert!(action.hint().detail == message);
            assert!(!action.hint().dispatchable);
            assert!(action.evidence().is_meaningful());
            assert!(action.evidence().lines().len() >= 4);
            assert!(action.reviewed_resume_command().is_none());
        }
    }

    fn navigation_fixture() -> (
        DecisionNavigation,
        ExceptionCandidateId,
        ExceptionCandidateId,
    ) {
        let base = 1_798_621_200_000_000_000u64;
        let make_summary = |session: &str, observed: u64| {
            let scope = scope(RAW_SOURCE, Some(session), None, Some("turn"));
            WorkSummary {
                contract_version: 1,
                scope: WorkSummaryScope {
                    source_session: SourceSessionKey {
                        source_id: scope.source_id.clone(),
                        session_id: session.to_owned(),
                    },
                    turn_worker: Some(TurnWorkerKey {
                        worker_id: None,
                        turn_id: Some("turn".into()),
                    }),
                    snapshot_id: Some(ReadSnapshot::from(7)),
                },
                task: SummaryValue::Unknown,
                source_session: SourceSessionSummary {
                    recorded_state: SummaryValue::Unknown,
                    relationship: SummaryValue::Unknown,
                    updated_at_unix_ns: Some(observed),
                },
                turn_worker: SummaryValue::Unknown,
                latest_action: SummaryValue::Unknown,
                pending_request: SummaryValue::Known(PendingRequestSummary {
                    kind: Some(NativeRequestKind::Approval),
                    reason: PendingRequestReason::Approval,
                    seen: Some(false),
                    fact: FactRef {
                        source_id: scope.source_id.clone(),
                        session_id: Some(session.to_owned()),
                        worker_id: None,
                        turn_id: Some("turn".into()),
                        operation_id: None,
                        event_id: format!("event-{session}"),
                        revision: 0,
                        observed_at_unix_ns: Some(observed),
                        snapshot_id: Some(ReadSnapshot::from(7)),
                    },
                }),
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
                    snapshot_id: Some(ReadSnapshot::from(7)),
                    reasons: Vec::new(),
                },
            }
        };
        let summaries = vec![
            make_summary("session-a", base + 200),
            make_summary("session-b", base + 100),
        ];
        let capture = CaptureCoverage {
            scope: CaptureScope {
                source_id: ExtensionId::parse(RAW_SOURCE).unwrap(),
                session_id: Some("session-a".into()),
                worker_id: None,
                turn_id: Some("turn".into()),
                snapshot_id: Some(ReadSnapshot::from(7)),
            },
            state: CaptureState::Captured,
            evidence: EvidenceCoverage {
                state: CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: Some(1),
                receipt_sequence: Some(1),
                snapshot_id: Some(ReadSnapshot::from(7)),
                reasons: Vec::<CoverageReason>::new(),
            },
            classes: Vec::new(),
            classes_truncated: false,
            reasons: Vec::new(),
        };
        let reduction = reduce_exception_candidates(&summaries, &[capture], false);
        let mut catalog = InboxCatalog::default();
        catalog.insert_source(RAW_SOURCE, "Codex");
        catalog.insert_owner(
            RAW_SOURCE,
            "session-a",
            None,
            InboxOwner::new("Task A", Some("payments"), "Codex", None),
        );
        catalog.insert_owner(
            RAW_SOURCE,
            "session-b",
            None,
            InboxOwner::new("Task B", Some("payments"), "Codex", None),
        );
        let navigation = DecisionNavigation::new(
            InboxQueue::build(&reduction, &catalog, &InboxRouteLookup::default()),
            super::super::InboxAvailability::Ready,
        );
        let a_id = navigation
            .queue()
            .items()
            .find(|item| item.task == "Task A")
            .map(|item| item.id.clone())
            .unwrap();
        let b_id = navigation
            .queue()
            .items()
            .find(|item| item.task == "Task B")
            .map(|item| item.id.clone())
            .unwrap();
        (navigation, a_id, b_id)
    }

    #[test]
    fn return_action_restores_exact_selection_after_action_return() {
        let (mut nav, a_id, b_id) = navigation_fixture();
        nav.set_filter(InboxFilter::NeedsResponse);
        nav.set_viewport(80, 24);
        assert!(nav.select_id(&a_id));
        let a_owner = nav.selected_owner().cloned().unwrap();
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        assert_eq!(nav.view(), InboxView::Inspector);
        let saved = ReturnSelection::capture(&mut nav);
        assert_eq!(nav.return_stack().len(), 2);

        // While the explicit action runs the list may refresh and selection
        // may move to another row.
        assert_eq!(nav.handle_key(KeyCode::Down), InboxEvent::None);
        assert_eq!(nav.selected_id(), Some(&b_id));

        let restored = saved.restore(&mut nav);
        assert_eq!(restored, ReturnRestore::Restored);
        assert_eq!(nav.view(), InboxView::Inspector);
        assert_eq!(nav.selected_id(), Some(&a_id));
        assert_eq!(nav.selected_owner(), Some(&a_owner));
        assert_eq!(nav.filter(), InboxFilter::NeedsResponse);
        assert_eq!(nav.return_stack().len(), 1);

        // Returning once more restores the queue place with the same selection.
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Queue);
        assert_eq!(nav.selected_id(), Some(&a_id));
        assert_eq!(nav.selected_owner(), Some(&a_owner));

        // Queue-origin captures restore selection too without inventing a
        // return-stack frame.
        let queue_saved = ReturnSelection::capture(&mut nav);
        assert!(nav.select_id(&b_id));
        assert_eq!(queue_saved.restore(&mut nav), ReturnRestore::Restored);
        assert_eq!(nav.selected_id(), Some(&a_id));
        assert_eq!(nav.view(), InboxView::Queue);
    }

    #[test]
    fn return_action_does_not_reselect_a_departed_owner() {
        let (mut nav, a_id, _) = navigation_fixture();
        assert!(nav.select_id(&a_id));
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        let saved = ReturnSelection::capture(&mut nav);
        let empty = reduce_exception_candidates(&[], &[], false);
        nav.apply_update(
            InboxQueue::build(
                &empty,
                &InboxCatalog::default(),
                &InboxRouteLookup::default(),
            ),
            super::super::InboxAvailability::Ready,
        );
        let restored = saved.restore(&mut nav);
        match restored {
            ReturnRestore::Restored => panic!("departed owner must not be reselected"),
            ReturnRestore::OwnerUnavailable { .. } | ReturnRestore::NoSelection => {
                if let Some(notice) = nav.notice() {
                    assert!(
                        notice.contains("left the queue")
                            || notice.contains("no runs")
                            || notice.contains("selected run"),
                        "unexpected notice: {notice}"
                    );
                }
            }
        }
        assert_ne!(nav.selected_id(), Some(&a_id));
    }
}
