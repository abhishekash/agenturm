#![allow(dead_code)]
//! Resolve one safe native return action for the selected exact owner.
//!
//! This module connects the ER-05 route proof states to the evidence inbox's
//! exact-owner presentation vocabulary. Resolution is explicit and on demand:
//! only the selected owner is checked, and the production proof adapter uses
//! ER-05's read-only route classification (it never focuses a pane). Nothing
//! in this module writes the clipboard, executes a resume command, approves a
//! request, or infers a live route from saved history. The returned resume
//! command is only a reviewed string for an explicit operator copy action.
//!
//! The five result categories are intentionally distinct:
//!
//! * [`DecisionReturnAction::Locate`] — one bounded verified live target;
//! * [`DecisionReturnAction::CopyReviewedResume`] — copy-only fallback with a
//!   reviewed command for a validated main session;
//! * [`DecisionReturnAction::Unknown`] — no exact route proof was resolved;
//! * [`DecisionReturnAction::Unsupported`] — worker, unsupported source,
//!   ambiguous terminal, unavailable platform, or invalid identifier;
//! * [`DecisionReturnAction::Revoked`] — stale/replaced proof, denied route,
//!   revoked proof, or a changed selected owner.

use agenturm_kernel::ExtensionId;
use agenturm_kernel::exception_candidates::ExceptionScope;
use agenturm_ui::evidence_inbox::{InboxNativeReturn, InboxOwnerKey, InboxRouteLookup};
use agenturm_ui::{ResumeRuntime, WorkAnchor};

use super::NativeRoute;
use super::terminal_route::{
    LiveTarget, PlatformLimitation, RouteState, SourceLimitation, StaleReason, valid_pane_id,
};

const OWNER_CHANGED_MESSAGE: &str = "The selected owner changed before the native return action was confirmed. Resolve the selected run again.";
const ROUTE_DENIED_MESSAGE: &str =
    "The native return route is not permitted for this selected owner. No terminal was selected.";
const PROOF_REVOKED_MESSAGE: &str =
    "The native return proof was revoked before handoff. No terminal was selected.";
const NO_ROUTE_RESOLVED_MESSAGE: &str = "No live terminal route was verified.";
const NO_EXACT_OWNER_MESSAGE: &str =
    "This row has no exact session owner, so no native terminal route was resolved.";
const VERIFIED_TARGET_MESSAGE: &str = "Verified unique live tmux target.";

/// Maximum bounded session identifier length accepted by the existing native
/// resume route.
const MAX_SESSION_BYTES: usize = 200;

/// Outcome supplied by a route-proof adapter for one exact owner.
///
/// `Route` carries the existing ER-05 typed state. `Denied` and `Revoked` let
/// a caller surface an authorization denial or an invalidated proof without
/// pretending the live probe found a target. `Unknown` means no proof was
/// available for this owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReturnProofOutcome {
    Route(RouteState),
    Denied,
    Revoked,
    Unknown,
}

/// On-demand proof source for exactly one selected owner. Implementations
/// must not focus terminals, write the clipboard, or execute commands.
pub(crate) trait ReturnProof {
    fn proof_for(&self, owner: &InboxOwnerKey) -> ReturnProofOutcome;
}

/// Production adapter over the existing ER-05 route checks. `NativeRoute::
/// state_of` performs the existing bounded, read-only probe (focus = false)
/// only when this adapter is explicitly asked for one selected owner.
pub(crate) struct Er05RouteProof<'a> {
    authority: Option<&'a crate::discovery::SourceAuthority>,
}

impl<'a> Er05RouteProof<'a> {
    pub(crate) fn new(authority: Option<&'a crate::discovery::SourceAuthority>) -> Self {
        Self { authority }
    }
}

impl ReturnProof for Er05RouteProof<'_> {
    fn proof_for(&self, owner: &InboxOwnerKey) -> ReturnProofOutcome {
        let anchor = WorkAnchor {
            source: owner.source_id.clone(),
            session: owner.session_id.clone(),
            worker: owner.worker_id.clone(),
            turn: None,
        };
        ReturnProofOutcome::Route(NativeRoute::state_of(&anchor, self.authority))
    }
}

/// Why no route could be resolved for the selected exact owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::enum_variant_names)] // Closed reason vocabulary for unresolved routes.
pub(crate) enum UnknownReason {
    /// The row has no exact session owner (for example a source-level row).
    NoExactOwner,
    /// The proof source reported no route for this owner.
    NoRouteResolved,
    /// The source is known only from saved history and is not uniquely
    /// configured in the current live source authority.
    NoConfiguredSourceBinding,
}

/// Why the selected owner cannot be offered a native return action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnsupportedReason {
    /// Workers never inherit a main-session route.
    Worker,
    /// Multiple live targets matched; no target may be guessed.
    AmbiguousTarget { candidates: usize },
    /// The configured source/provider binding cannot offer a route.
    Source(SourceLimitation),
    /// Live terminal routing is unavailable on this host/transport.
    Platform(PlatformLimitation),
    /// The session or source identifier is not safe for a native route.
    InvalidIdentifier,
}

/// Why a previously valid or requested route is now revoked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RevokedReason {
    /// The ER-05 proof became stale (process replaced, target vanished,
    /// request/snapshot/history changed).
    StaleEvidence(StaleReason),
    /// The route was explicitly denied for this owner.
    RouteDenied,
    /// The proof was explicitly revoked.
    ProofRevoked,
    /// The selected owner changed before the action was confirmed.
    OwnerChanged,
}

/// Context for a copy-only reviewed resume command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CopyFallbackContext {
    /// No unique live target was verified.
    NoLiveTarget,
    /// Live terminal routing is unavailable on this host/transport, but a
    /// safe copy fallback is supported.
    PlatformUnavailable { reason: PlatformLimitation },
}

/// A reviewed native resume command string. Its debug representation never
/// prints the command or the recorded session identifier.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct ReviewedResumeCommand(String);

impl ReviewedResumeCommand {
    fn reviewed(runtime: ResumeRuntime, session: &str) -> Option<Self> {
        if !safe_session_identifier(session) {
            return None;
        }
        let prefix = match runtime {
            ResumeRuntime::Codex => "codex resume",
            ResumeRuntime::Claude => "claude --resume",
        };
        Some(Self(format!("{prefix} {session}")))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ReviewedResumeCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReviewedResumeCommand(<withheld>)")
    }
}

/// One safe native-return decision for the selected exact owner.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DecisionReturnAction {
    /// A unique verified live target may be located by an explicit operator
    /// action after rechecking this proof.
    Locate,
    /// Only a reviewed resume command may be copied by the operator. The
    /// command is never executed by this module.
    CopyReviewedResume {
        runtime: ResumeRuntime,
        context: CopyFallbackContext,
        command: ReviewedResumeCommand,
    },
    /// No route proof was resolved for this exact owner.
    Unknown { reason: UnknownReason },
    /// The owner or route cannot offer a native return action.
    Unsupported { reason: UnsupportedReason },
    /// The route/proof is stale, denied, revoked, or belongs to another owner.
    Revoked { reason: RevokedReason },
}

impl DecisionReturnAction {
    /// True only for a uniquely verified live target.
    pub(crate) fn offers_locate(&self) -> bool {
        matches!(self, Self::Locate)
    }

    /// The reviewed copy-only resume command, when this action is a safe
    /// fallback. No other action exposes command text.
    pub(crate) fn reviewed_resume_command(&self) -> Option<&str> {
        match self {
            Self::CopyReviewedResume { command, .. } => Some(command.as_str()),
            _ => None,
        }
    }

    /// Copy fallback runtime for a safe fallback action.
    pub(crate) fn copy_runtime(&self) -> Option<(ResumeRuntime, CopyFallbackContext)> {
        match self {
            Self::CopyReviewedResume {
                runtime, context, ..
            } => Some((*runtime, *context)),
            _ => None,
        }
    }

    /// Operator-safe message. Never includes raw identifiers, commands,
    /// paths, payloads, pane ids, or process ids.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Locate => VERIFIED_TARGET_MESSAGE,
            Self::CopyReviewedResume { context, .. } => match context {
                CopyFallbackContext::NoLiveTarget => super::terminal_route::SAFE_COPY_MESSAGE,
                CopyFallbackContext::PlatformUnavailable { reason } => {
                    RouteState::UnavailablePlatform {
                        reason: *reason,
                        copy_fallback: None,
                    }
                    .message()
                }
            },
            Self::Unknown { reason } => match reason {
                UnknownReason::NoExactOwner => NO_EXACT_OWNER_MESSAGE,
                UnknownReason::NoRouteResolved => NO_ROUTE_RESOLVED_MESSAGE,
                UnknownReason::NoConfiguredSourceBinding => RouteState::UnsupportedSource {
                    reason: SourceLimitation::NoUniqueSourceBinding,
                }
                .message(),
            },
            Self::Unsupported { reason } => match reason {
                UnsupportedReason::Worker => RouteState::UnsupportedWorker.message(),
                UnsupportedReason::AmbiguousTarget { candidates } => RouteState::AmbiguousTarget {
                    candidates: *candidates,
                }
                .message(),
                UnsupportedReason::Source(source) => {
                    RouteState::UnsupportedSource { reason: *source }.message()
                }
                UnsupportedReason::Platform(platform) => RouteState::UnavailablePlatform {
                    reason: *platform,
                    copy_fallback: None,
                }
                .message(),
                UnsupportedReason::InvalidIdentifier => RouteState::UnsupportedSource {
                    reason: SourceLimitation::InvalidSessionIdentifier,
                }
                .message(),
            },
            Self::Revoked { reason } => match reason {
                RevokedReason::StaleEvidence(stale) => {
                    RouteState::StaleEvidence { reason: *stale }.message()
                }
                RevokedReason::RouteDenied => ROUTE_DENIED_MESSAGE,
                RevokedReason::ProofRevoked => PROOF_REVOKED_MESSAGE,
                RevokedReason::OwnerChanged => OWNER_CHANGED_MESSAGE,
            },
        }
    }

    /// Map this typed action into the existing inbox native-return vocabulary
    /// for presentation in `InboxRouteLookup`.
    pub(crate) fn to_inbox_native_return(&self) -> InboxNativeReturn {
        match self {
            Self::Locate => InboxNativeReturn::VerifiedLiveTarget,
            Self::CopyReviewedResume { context, .. } => match context {
                CopyFallbackContext::NoLiveTarget => InboxNativeReturn::SafeResumeCopyFallback,
                CopyFallbackContext::PlatformUnavailable { .. } => {
                    InboxNativeReturn::UnavailablePlatform {
                        copy_fallback: true,
                    }
                }
            },
            Self::Unknown { .. } => InboxNativeReturn::Unknown,
            Self::Unsupported { reason } => match reason {
                UnsupportedReason::Worker => InboxNativeReturn::UnsupportedWorker,
                UnsupportedReason::AmbiguousTarget { candidates } => {
                    InboxNativeReturn::AmbiguousTarget {
                        candidates: *candidates,
                    }
                }
                UnsupportedReason::Platform(_) => InboxNativeReturn::UnavailablePlatform {
                    copy_fallback: false,
                },
                UnsupportedReason::Source(_) | UnsupportedReason::InvalidIdentifier => {
                    InboxNativeReturn::UnsupportedSource
                }
            },
            Self::Revoked { reason } => InboxNativeReturn::StaleEvidence {
                target_vanished: matches!(
                    reason,
                    RevokedReason::StaleEvidence(StaleReason::TargetVanished)
                ),
                copy_fallback: false,
            },
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
enum RecordedProof {
    NotConsulted,
    Outcome(ReturnProofOutcome),
}

/// Exact owner resolution result. The captured proof is kept privately so a
/// later explicit confirmation can detect a replaced target or changed owner.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct DecisionReturn {
    owner: InboxOwnerKey,
    action: DecisionReturnAction,
    proof: RecordedProof,
}

impl std::fmt::Debug for DecisionReturn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DecisionReturn")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

impl DecisionReturn {
    pub(crate) fn owner(&self) -> &InboxOwnerKey {
        &self.owner
    }

    pub(crate) fn action(&self) -> &DecisionReturnAction {
        &self.action
    }

    pub(crate) fn native_return(&self) -> InboxNativeReturn {
        self.action.to_inbox_native_return()
    }

    /// Record this exact owner's state into the caller's existing lookup. No
    /// other owner's state is created or changed.
    pub(crate) fn record_in_lookup(&self, lookup: &mut InboxRouteLookup) {
        lookup.insert(
            self.owner.source_id.clone(),
            self.owner.session_id.clone(),
            self.owner.worker_id.as_deref(),
            self.action.to_inbox_native_return(),
        );
    }

    /// Build a lookup containing only this resolved exact owner.
    pub(crate) fn selected_lookup(&self) -> InboxRouteLookup {
        let mut lookup = InboxRouteLookup::default();
        self.record_in_lookup(&mut lookup);
        lookup
    }

    /// Recheck this action against the currently selected exact owner and a
    /// fresh proof. A changed owner is revoked without consulting the proof.
    /// A verified live target that vanished or changed identity becomes
    /// revoked rather than silently retargeted. A live target appearing over
    /// a copy fallback is preferred so a live session is never duplicated.
    pub(crate) fn recheck(
        &self,
        selected_owner: &InboxOwnerKey,
        proof: &impl ReturnProof,
    ) -> DecisionReturn {
        if &self.owner != selected_owner {
            return DecisionReturn {
                owner: self.owner.clone(),
                action: DecisionReturnAction::Revoked {
                    reason: RevokedReason::OwnerChanged,
                },
                proof: RecordedProof::NotConsulted,
            };
        }
        let fresh = resolve_selected_owner(selected_owner, proof);
        if matches!(self.action, DecisionReturnAction::Locate) {
            let previously_verified = matches!(
                self.proof,
                RecordedProof::Outcome(ReturnProofOutcome::Route(
                    RouteState::VerifiedLiveTarget { .. }
                ))
            );
            if previously_verified {
                return match &fresh.proof {
                    RecordedProof::Outcome(ReturnProofOutcome::Route(
                        RouteState::VerifiedLiveTarget { target: current },
                    )) => match &self.proof {
                        RecordedProof::Outcome(ReturnProofOutcome::Route(
                            RouteState::VerifiedLiveTarget { target: expected },
                        )) if expected == current => fresh,
                        _ => revoked(
                            selected_owner,
                            RevokedReason::StaleEvidence(StaleReason::TargetReplaced),
                        ),
                    },
                    _ => revoked(
                        selected_owner,
                        RevokedReason::StaleEvidence(StaleReason::TargetVanished),
                    ),
                };
            }
        }
        fresh
    }

    /// Scope-based confirmation for the app's selected inbox row. Invalid or
    /// worker scopes are rejected without consulting the proof.
    pub(crate) fn recheck_scope(
        &self,
        selected_scope: &ExceptionScope,
        proof: &impl ReturnProof,
    ) -> DecisionReturn {
        match selected_owner_key(selected_scope) {
            Ok(selected_owner) => self.recheck(&selected_owner, proof),
            Err(action) => DecisionReturn {
                owner: self.owner.clone(),
                action,
                proof: RecordedProof::NotConsulted,
            },
        }
    }
}

fn revoked(owner: &InboxOwnerKey, reason: RevokedReason) -> DecisionReturn {
    DecisionReturn {
        owner: owner.clone(),
        action: DecisionReturnAction::Revoked { reason },
        proof: RecordedProof::NotConsulted,
    }
}

fn safe_session_identifier(session: &str) -> bool {
    session.len() <= MAX_SESSION_BYTES
        && session
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn validate_selected_owner(owner: &InboxOwnerKey) -> Result<(), DecisionReturnAction> {
    if owner.worker_id.is_some() {
        return Err(DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::Worker,
        });
    }
    if ExtensionId::parse(owner.source_id.clone()).is_err() {
        return Err(DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::InvalidIdentifier,
        });
    }
    if !safe_session_identifier(&owner.session_id) {
        return Err(DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::InvalidIdentifier,
        });
    }
    Ok(())
}

/// Convert one selected inbox scope into its exact owner key. Missing sessions
/// are explicitly unknown; workers are always unsupported and never inherit a
/// session route.
pub(crate) fn selected_owner_key(
    scope: &ExceptionScope,
) -> Result<InboxOwnerKey, DecisionReturnAction> {
    if scope.worker_id.is_some() {
        return Err(DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::Worker,
        });
    }
    let Some(session_id) = scope.session_id.clone() else {
        return Err(DecisionReturnAction::Unknown {
            reason: UnknownReason::NoExactOwner,
        });
    };
    let owner = InboxOwnerKey::new(scope.source_id.as_str(), session_id, None);
    validate_selected_owner(&owner)?;
    Ok(owner)
}

/// Resolve the selected exact owner on demand using a caller-supplied proof
/// source. Static exclusions (worker, malformed/malicious identifiers, or a
/// missing session) return before the proof source is consulted.
pub(crate) fn resolve_selected(scope: &ExceptionScope, proof: &impl ReturnProof) -> DecisionReturn {
    match selected_owner_key(scope) {
        Ok(owner) => resolve_selected_owner(&owner, proof),
        Err(action) => DecisionReturn {
            owner: InboxOwnerKey::new(
                scope.source_id.as_str(),
                scope.session_id.clone().unwrap_or_default(),
                scope.worker_id.as_deref(),
            ),
            action,
            proof: RecordedProof::NotConsulted,
        },
    }
}

/// Resolve one exact owner key on demand. Only this owner is passed to the
/// proof source.
pub(crate) fn resolve_selected_owner(
    owner: &InboxOwnerKey,
    proof: &impl ReturnProof,
) -> DecisionReturn {
    if let Err(action) = validate_selected_owner(owner) {
        return DecisionReturn {
            owner: owner.clone(),
            action,
            proof: RecordedProof::NotConsulted,
        };
    }
    let outcome = proof.proof_for(owner);
    let action = classify_outcome(owner, &outcome);
    DecisionReturn {
        owner: owner.clone(),
        action,
        proof: RecordedProof::Outcome(outcome),
    }
}

/// Production entry point: resolve only the selected exact owner through the
/// existing ER-05 read-only route proof.
pub(crate) fn resolve_selected_with_authority(
    scope: &ExceptionScope,
    authority: Option<&crate::discovery::SourceAuthority>,
) -> DecisionReturn {
    resolve_selected(scope, &Er05RouteProof::new(authority))
}

fn classify_outcome(owner: &InboxOwnerKey, outcome: &ReturnProofOutcome) -> DecisionReturnAction {
    match outcome {
        ReturnProofOutcome::Route(state) => classify_route_state(owner, state),
        ReturnProofOutcome::Denied => DecisionReturnAction::Revoked {
            reason: RevokedReason::RouteDenied,
        },
        ReturnProofOutcome::Revoked => DecisionReturnAction::Revoked {
            reason: RevokedReason::ProofRevoked,
        },
        ReturnProofOutcome::Unknown => DecisionReturnAction::Unknown {
            reason: UnknownReason::NoRouteResolved,
        },
    }
}

fn classify_route_state(owner: &InboxOwnerKey, state: &RouteState) -> DecisionReturnAction {
    // Defensive exactness even when a proof adapter is called directly.
    if let Err(action) = validate_selected_owner(owner) {
        return action;
    }
    match state {
        RouteState::VerifiedLiveTarget { target } => {
            if bounded_target(target) {
                DecisionReturnAction::Locate
            } else {
                DecisionReturnAction::Revoked {
                    reason: RevokedReason::StaleEvidence(StaleReason::TargetReplaced),
                }
            }
        }
        RouteState::SafeResumeCopyFallback { runtime } => {
            copy_action(owner, *runtime, CopyFallbackContext::NoLiveTarget)
        }
        RouteState::AmbiguousTarget { candidates } => DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::AmbiguousTarget {
                candidates: *candidates,
            },
        },
        RouteState::UnsupportedWorker => DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::Worker,
        },
        RouteState::UnavailablePlatform {
            reason,
            copy_fallback,
        } => match copy_fallback {
            Some(runtime) => copy_action(
                owner,
                *runtime,
                CopyFallbackContext::PlatformUnavailable { reason: *reason },
            ),
            None => DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Platform(*reason),
            },
        },
        RouteState::StaleEvidence { reason } => DecisionReturnAction::Revoked {
            reason: RevokedReason::StaleEvidence(*reason),
        },
        RouteState::UnsupportedSource { reason } => match reason {
            // A source that exists only in saved history has no unique live
            // binding. Keep that distinct from a known unsupported provider
            // or invalid identifier.
            SourceLimitation::NoUniqueSourceBinding => DecisionReturnAction::Unknown {
                reason: UnknownReason::NoConfiguredSourceBinding,
            },
            SourceLimitation::InvalidSessionIdentifier => DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::InvalidIdentifier,
            },
            other => DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Source(*other),
            },
        },
    }
}

fn copy_action(
    owner: &InboxOwnerKey,
    runtime: ResumeRuntime,
    context: CopyFallbackContext,
) -> DecisionReturnAction {
    match ReviewedResumeCommand::reviewed(runtime, &owner.session_id) {
        Some(command) => DecisionReturnAction::CopyReviewedResume {
            runtime,
            context,
            command,
        },
        None => DecisionReturnAction::Unsupported {
            reason: UnsupportedReason::InvalidIdentifier,
        },
    }
}

fn bounded_target(target: &LiveTarget) -> bool {
    valid_pane_id(&target.pane)
        && target.pane_pid > 0
        && target.process_pid > 0
        && target.process_start > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{AuthorizedSource, SourceAuthority};
    use std::cell::{Cell, RefCell};

    struct MockProof {
        outcome: RefCell<ReturnProofOutcome>,
        calls: Cell<usize>,
        owners: RefCell<Vec<InboxOwnerKey>>,
    }

    impl MockProof {
        fn new(outcome: ReturnProofOutcome) -> Self {
            Self {
                outcome: RefCell::new(outcome),
                calls: Cell::new(0),
                owners: RefCell::new(Vec::new()),
            }
        }

        fn set(&self, outcome: ReturnProofOutcome) {
            *self.outcome.borrow_mut() = outcome;
        }

        fn calls(&self) -> usize {
            self.calls.get()
        }

        fn owners(&self) -> Vec<InboxOwnerKey> {
            self.owners.borrow().clone()
        }
    }

    impl ReturnProof for MockProof {
        fn proof_for(&self, owner: &InboxOwnerKey) -> ReturnProofOutcome {
            self.calls.set(self.calls.get() + 1);
            self.owners.borrow_mut().push(owner.clone());
            self.outcome.borrow().clone()
        }
    }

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

    fn target(start: u64) -> LiveTarget {
        LiveTarget {
            pane: "%3".into(),
            pane_pid: 80,
            process_pid: 100,
            process_start: start,
        }
    }

    fn authority_with(source_id: &str, plugin_id: &str) -> SourceAuthority {
        SourceAuthority {
            follow: None,
            sources: vec![AuthorizedSource {
                source_id: source_id.into(),
                plugin_id: plugin_id.into(),
                source_root: std::path::PathBuf::new(),
            }],
            codex_home: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        }
    }

    #[test]
    fn locate_is_only_for_a_bounded_verified_target_and_projection_has_no_side_effects() {
        let selected = scope(
            "harness.codex.local",
            Some("session-22"),
            None,
            Some("turn-a"),
        );
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(5),
        }));
        let resolved = resolve_selected(&selected, &proof);
        assert_eq!(
            resolved.owner(),
            &owner("harness.codex.local", "session-22", None)
        );
        assert_eq!(resolved.action(), &DecisionReturnAction::Locate);
        assert!(resolved.action().offers_locate());
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert_eq!(resolved.action().message(), VERIFIED_TARGET_MESSAGE);
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::VerifiedLiveTarget
        );
        assert_eq!(proof.calls(), 1);
        assert_eq!(
            proof.owners(),
            vec![owner("harness.codex.local", "session-22", None)]
        );

        // Recording/presenting the selected result must not consult the proof
        // again or touch any other owner.
        let mut lookup = InboxRouteLookup::default();
        resolved.record_in_lookup(&mut lookup);
        assert_eq!(proof.calls(), 1);
        assert_eq!(
            lookup.state_for(&selected),
            InboxNativeReturn::VerifiedLiveTarget
        );
        let other = scope(
            "harness.claude.local",
            Some("session-22"),
            None,
            Some("turn-a"),
        );
        assert_eq!(lookup.state_for(&other), InboxNativeReturn::Unknown);
        assert_eq!(resolved.selected_lookup(), lookup);
        let debug = format!("{resolved:?} {}", resolved.action().message());
        assert!(!debug.contains("session-22"));
        assert!(!debug.contains("%3"));
        assert!(!debug.contains("100"));

        // A malformed target is never presented as a live locate action.
        for malformed in [
            LiveTarget {
                pane: "3".into(),
                ..target(5)
            },
            LiveTarget {
                pane_pid: 0,
                ..target(5)
            },
            LiveTarget {
                process_start: 0,
                ..target(5)
            },
        ] {
            let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
                target: malformed,
            }));
            let resolved = resolve_selected(&selected, &proof);
            assert!(!resolved.action().offers_locate());
            assert_eq!(
                resolved.action(),
                &DecisionReturnAction::Revoked {
                    reason: RevokedReason::StaleEvidence(StaleReason::TargetReplaced)
                }
            );
        }
    }

    #[test]
    fn copy_reviewed_resume_command_is_safe_and_distinct_from_locate_or_unknown() {
        let selected = scope("harness.claude.local", Some("session-22"), None, None);
        let proof = MockProof::new(ReturnProofOutcome::Route(
            RouteState::SafeResumeCopyFallback {
                runtime: ResumeRuntime::Claude,
            },
        ));
        let resolved = resolve_selected(&selected, &proof);
        assert_eq!(
            resolved.action().reviewed_resume_command(),
            Some("claude --resume session-22")
        );
        assert!(!resolved.action().offers_locate());
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::SafeResumeCopyFallback
        );
        assert_eq!(
            resolved.selected_lookup().state_for(&selected),
            InboxNativeReturn::SafeResumeCopyFallback
        );
        assert!(resolved.action().message().contains("copy only"));

        let codex = MockProof::new(ReturnProofOutcome::Route(
            RouteState::SafeResumeCopyFallback {
                runtime: ResumeRuntime::Codex,
            },
        ));
        let resolved = resolve_selected(&selected, &codex);
        assert_eq!(
            resolved.action().reviewed_resume_command(),
            Some("codex resume session-22")
        );
        assert_eq!(
            resolved.action().copy_runtime(),
            Some((ResumeRuntime::Codex, CopyFallbackContext::NoLiveTarget))
        );

        // Unsupported platform with an explicit safe fallback stays copy-only
        // and records the platform unavailable state.
        let unavailable_copy =
            MockProof::new(ReturnProofOutcome::Route(RouteState::UnavailablePlatform {
                reason: PlatformLimitation::NoTmux,
                copy_fallback: Some(ResumeRuntime::Codex),
            }));
        let resolved = resolve_selected(&selected, &unavailable_copy);
        assert_eq!(
            resolved.action().reviewed_resume_command(),
            Some("codex resume session-22")
        );
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::UnavailablePlatform {
                copy_fallback: true
            }
        );
        assert!(!resolved.action().offers_locate());

        // Without a safe fallback the platform stays unsupported.
        let unavailable_none =
            MockProof::new(ReturnProofOutcome::Route(RouteState::UnavailablePlatform {
                reason: PlatformLimitation::UnsupportedOs,
                copy_fallback: None,
            }));
        let resolved = resolve_selected(&selected, &unavailable_none);
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Platform(PlatformLimitation::UnsupportedOs)
            }
        ));
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::UnavailablePlatform {
                copy_fallback: false
            }
        );

        // A provider without a copy fallback is unsupported, not guessed.
        let no_copy = MockProof::new(ReturnProofOutcome::Route(RouteState::UnsupportedSource {
            reason: SourceLimitation::ResumeFallbackUnsupported,
        }));
        let resolved = resolve_selected(&selected, &no_copy);
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Source(SourceLimitation::ResumeFallbackUnsupported)
            }
        ));
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert!(
            resolved
                .action()
                .message()
                .contains("no safe resume-copy fallback")
        );
    }

    #[test]
    fn stale_process_denied_and_revoked_proofs_are_revoked_not_located_or_copied() {
        let selected = scope("harness.codex.local", Some("session-22"), None, None);
        for (stale, vanished) in [
            (StaleReason::TargetReplaced, false),
            (StaleReason::RequestChanged, false),
            (StaleReason::TargetVanished, true),
        ] {
            let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::StaleEvidence {
                reason: stale,
            }));
            let resolved = resolve_selected(&selected, &proof);
            assert!(matches!(
                resolved.action(),
                DecisionReturnAction::Revoked {
                    reason: RevokedReason::StaleEvidence(_)
                }
            ));
            assert!(!resolved.action().offers_locate());
            assert!(resolved.action().reviewed_resume_command().is_none());
            assert_eq!(
                resolved.native_return(),
                InboxNativeReturn::StaleEvidence {
                    target_vanished: vanished,
                    copy_fallback: false,
                }
            );
            assert!(
                resolved.action().message().contains("changed")
                    || resolved.action().message().contains("disappeared")
                    || resolved.action().message().contains("replaced")
            );
        }

        let denied = MockProof::new(ReturnProofOutcome::Denied);
        let resolved = resolve_selected(&selected, &denied);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::RouteDenied
            }
        );
        assert!(!resolved.action().offers_locate());
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert!(resolved.action().message().contains("not permitted"));
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::StaleEvidence {
                target_vanished: false,
                copy_fallback: false,
            }
        );

        let revoked_proof = MockProof::new(ReturnProofOutcome::Revoked);
        let resolved = resolve_selected(&selected, &revoked_proof);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::ProofRevoked
            }
        );
        assert!(resolved.action().message().contains("revoked"));

        // Rechecking a previously verified live target detects a replaced
        // process generation or a vanished target before handoff.
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(5),
        }));
        let selected_key = owner("harness.codex.local", "session-22", None);
        let resolved = resolve_selected_owner(&selected_key, &proof);
        assert!(resolved.action().offers_locate());
        let same = resolved.recheck(&selected_key, &proof);
        assert!(same.action().offers_locate());
        assert_eq!(proof.calls(), 2);

        proof.set(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(6),
        }));
        let replaced = resolved.recheck(&selected_key, &proof);
        assert_eq!(
            replaced.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::StaleEvidence(StaleReason::TargetReplaced)
            }
        );
        assert!(!replaced.action().offers_locate());
        assert_eq!(proof.calls(), 3);

        proof.set(ReturnProofOutcome::Route(
            RouteState::SafeResumeCopyFallback {
                runtime: ResumeRuntime::Codex,
            },
        ));
        let vanished = resolved.recheck(&selected_key, &proof);
        assert_eq!(
            vanished.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::StaleEvidence(StaleReason::TargetVanished)
            }
        );
        assert!(vanished.action().reviewed_resume_command().is_none());
    }

    #[test]
    fn ambiguous_terminal_is_explicit_and_never_guesses_a_target() {
        let selected = scope("harness.codex.local", Some("session-22"), None, None);
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::AmbiguousTarget {
            candidates: 2,
        }));
        let resolved = resolve_selected(&selected, &proof);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::AmbiguousTarget { candidates: 2 }
            }
        );
        assert!(!resolved.action().offers_locate());
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert!(
            resolved
                .action()
                .message()
                .contains("Multiple live terminal targets")
        );
        assert_eq!(
            resolved.native_return(),
            InboxNativeReturn::AmbiguousTarget { candidates: 2 }
        );
        assert_eq!(
            resolved.selected_lookup().state_for(&selected),
            InboxNativeReturn::AmbiguousTarget { candidates: 2 }
        );
    }

    #[test]
    fn worker_never_inherits_the_main_session_route_and_never_probes() {
        let main = scope(
            "harness.codex.local",
            Some("session-22"),
            None,
            Some("turn-main"),
        );
        let worker = scope(
            "harness.codex.local",
            Some("session-22"),
            Some("worker-a"),
            Some("turn-worker"),
        );
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(5),
        }));
        let resolved_main = resolve_selected(&main, &proof);
        assert!(resolved_main.action().offers_locate());
        assert_eq!(proof.calls(), 1);

        let resolved_worker = resolve_selected(&worker, &proof);
        assert_eq!(
            resolved_worker.action(),
            &DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Worker
            }
        );
        assert!(!resolved_worker.action().offers_locate());
        assert!(resolved_worker.action().reviewed_resume_command().is_none());
        assert_eq!(
            resolved_worker.native_return(),
            InboxNativeReturn::UnsupportedWorker
        );
        // Static exclusion happens before any proof/probe.
        assert_eq!(proof.calls(), 1);
        let debug = format!("{resolved_worker:?} {}", resolved_worker.action().message());
        assert!(!debug.contains("worker-a"));
        assert!(!debug.contains("session-22"));

        // Recording the main session route never supplies a worker route.
        let lookup = resolved_main.selected_lookup();
        assert_eq!(lookup.state_for(&worker), InboxNativeReturn::Unknown);
        assert_eq!(
            lookup.state_for(&main),
            InboxNativeReturn::VerifiedLiveTarget
        );
    }

    #[test]
    fn saved_only_source_is_unknown_until_an_exact_live_binding_exists() {
        let saved_only = scope(
            "harness.saved-only",
            Some("session-22"),
            None,
            Some("turn-a"),
        );
        let empty = SourceAuthority {
            follow: None,
            sources: Vec::new(),
            codex_home: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let resolved = resolve_selected_with_authority(&saved_only, Some(&empty));
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Unknown {
                reason: UnknownReason::NoConfiguredSourceBinding
            }
        );
        assert!(!resolved.action().offers_locate());
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert_eq!(resolved.native_return(), InboxNativeReturn::Unknown);
        assert!(
            resolved
                .action()
                .message()
                .contains("No unique configured native source")
        );

        // Missing authority is equally unknown, never inferred from saved rows.
        let no_authority = resolve_selected_with_authority(&saved_only, None);
        assert_eq!(no_authority.action(), resolved.action());

        // A proof source with no route record is also explicitly unknown.
        let no_proof = MockProof::new(ReturnProofOutcome::Unknown);
        let resolved = resolve_selected(&saved_only, &no_proof);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Unknown {
                reason: UnknownReason::NoRouteResolved
            }
        );
        assert_eq!(resolved.native_return(), InboxNativeReturn::Unknown);

        // A configured but unsupported provider is explicitly unsupported.
        let unsupported = authority_with("harness.saved-only", "fixture.independent-adapter");
        let resolved = resolve_selected_with_authority(&saved_only, Some(&unsupported));
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Source(SourceLimitation::UnsupportedPlugin)
            }
        ));
        assert!(!resolved.action().offers_locate());
        assert!(resolved.action().reviewed_resume_command().is_none());
    }

    #[test]
    fn owner_change_revokes_without_probing_and_records_only_the_original_owner() {
        let selected = scope("harness.codex.local", Some("session-22"), None, None);
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(5),
        }));
        let resolved = resolve_selected(&selected, &proof);
        assert!(resolved.action().offers_locate());
        assert_eq!(proof.calls(), 1);

        let changed = owner("harness.claude.local", "session-22", None);
        let rechecked = resolved.recheck(&changed, &proof);
        assert_eq!(
            rechecked.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::OwnerChanged
            }
        );
        assert!(!rechecked.action().offers_locate());
        assert!(rechecked.action().reviewed_resume_command().is_none());
        // The wrong owner is rejected before another proof/probe.
        assert_eq!(proof.calls(), 1);
        assert_eq!(rechecked.owner(), resolved.owner());
        let original_lookup = rechecked.selected_lookup();
        assert_eq!(
            original_lookup.state_for(&selected),
            InboxNativeReturn::StaleEvidence {
                target_vanished: false,
                copy_fallback: false,
            }
        );
        let changed_scope = scope("harness.claude.local", Some("session-22"), None, None);
        assert_eq!(
            original_lookup.state_for(&changed_scope),
            InboxNativeReturn::Unknown
        );

        // A worker selected after a main-session route resolves is likewise
        // revoked as a changed owner, never retargeted to the main session.
        let worker = owner("harness.codex.local", "session-22", Some("worker-a"));
        let rechecked = resolved.recheck(&worker, &proof);
        assert_eq!(
            rechecked.action(),
            &DecisionReturnAction::Revoked {
                reason: RevokedReason::OwnerChanged
            }
        );
        assert_eq!(proof.calls(), 1);
    }

    #[test]
    fn missing_session_and_malicious_identifiers_are_rejected_before_proof_or_command() {
        let proof = MockProof::new(ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: target(5),
        }));
        let missing_session = scope("harness.codex.local", None, None, None);
        let resolved = resolve_selected(&missing_session, &proof);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Unknown {
                reason: UnknownReason::NoExactOwner
            }
        );
        assert!(!resolved.action().offers_locate());
        assert_eq!(proof.calls(), 0);

        for malicious in [
            "",
            "--help",
            "1;pwd",
            "one two",
            "line\nnext",
            "$(touch /tmp/agenturm-pwn)",
            "session;rm -rf /",
            "session\u{0000}tail",
        ] {
            let selected = scope("harness.codex.local", Some(malicious), None, None);
            let resolved = resolve_selected(&selected, &proof);
            assert_eq!(
                resolved.action(),
                &DecisionReturnAction::Unsupported {
                    reason: UnsupportedReason::InvalidIdentifier
                },
                "malicious session {malicious:?} must be rejected"
            );
            assert!(!resolved.action().offers_locate());
            assert!(resolved.action().reviewed_resume_command().is_none());
            assert_eq!(proof.calls(), 0);
            let text = format!(
                "{resolved:?} {} {:?}",
                resolved.action().message(),
                resolved.native_return()
            );
            if !malicious.is_empty() {
                assert!(!text.contains(malicious));
            }
            assert!(!text.contains("agenturm-pwn"));
        }

        let too_long = "x".repeat(MAX_SESSION_BYTES + 1);
        let resolved = resolve_selected(
            &scope("harness.codex.local", Some(&too_long), None, None),
            &proof,
        );
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::InvalidIdentifier
            }
        ));
        assert_eq!(proof.calls(), 0);

        // A malicious source key is rejected before the proof even when the
        // session identifier is safe.
        let malicious_owner = owner("harness.bad;rm -rf /", "session-22", None);
        let resolved = resolve_selected_owner(&malicious_owner, &proof);
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::InvalidIdentifier
            }
        ));
        assert_eq!(proof.calls(), 0);
        assert!(!format!("{resolved:?}").contains("rm -rf"));

        // Malicious worker identifiers never fall back to the safe session.
        let malicious_worker = scope(
            "harness.codex.local",
            Some("session-22"),
            Some("worker;touch /tmp/agenturm-pwn"),
            None,
        );
        let resolved = resolve_selected(&malicious_worker, &proof);
        assert_eq!(
            resolved.action(),
            &DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::Worker
            }
        );
        assert_eq!(proof.calls(), 0);
        assert!(!format!("{resolved:?}").contains("agenturm-pwn"));
    }

    #[test]
    fn proof_fallback_with_a_malformed_session_never_formats_a_command() {
        let proof = MockProof::new(ReturnProofOutcome::Route(
            RouteState::SafeResumeCopyFallback {
                runtime: ResumeRuntime::Codex,
            },
        ));
        let malicious = owner("harness.codex.local", "session;rm", None);
        let resolved = resolve_selected_owner(&malicious, &proof);
        assert!(matches!(
            resolved.action(),
            DecisionReturnAction::Unsupported {
                reason: UnsupportedReason::InvalidIdentifier
            }
        ));
        assert!(resolved.action().reviewed_resume_command().is_none());
        assert_eq!(proof.calls(), 0);
    }
}
