#![allow(dead_code)]
//! Explicit native-return dispatch for the selected waiting owner.
//!
//! The display hint and the dispatch path share one resolver:
//! [`prepare_selected`] resolves the exact selected owner through the A8
//! `workflow_route::decision_return` boundary and maps it through the UI
//! [`resolve_return_action`] resolver. The returned [`PreparedReturn`] carries
//! both the operator hint and the captured proof. Explicit activation must
//! recheck the exact owner and a fresh proof through A8 before invoking the
//! action sink once; revoked, replaced, worker or changed-owner states fall
//! back to evidence and never dispatch.
//!
//! Preparation never focuses a terminal, writes the clipboard, executes a
//! command or calls the action sink. Only the explicit [`activate_selected`]
//! call invokes the sink, and the sink contract has no execute operation:
//! `locate` reuses the existing ER-05 locator, while `copy_reviewed_resume`
//! only hands reviewed copy text to the caller's explicit clipboard path. The
//! reviewed resume text is never executed here.

use agenturm_ui::WorkAnchor;
use agenturm_ui::evidence_inbox::return_action::{
    ReturnAction, ReturnActionHint, ReturnActionKind, ReturnResolution, resolve_return_action,
    reviewed_resume_command_is_safe,
};
use agenturm_ui::evidence_inbox::{InboxItem, InboxOwnerKey};

use crate::discovery::SourceAuthority;
use crate::workflow_route::NativeRoute;
use crate::workflow_route::decision_return::{
    DecisionReturn, Er05RouteProof, ReturnProof, resolve_selected,
};

/// Sink invoked only by an explicit operator activation. Implementations must
/// not execute resume text: `locate` may reuse the existing terminal locator,
/// while `copy_reviewed_resume` only accepts copy-only resume text for the
/// caller's explicit clipboard delivery.
pub(crate) trait ReturnActionSink {
    fn locate(&mut self, owner: &InboxOwnerKey) -> Result<String, String>;
    fn copy_reviewed_resume(
        &mut self,
        owner: &InboxOwnerKey,
        command: &str,
    ) -> Result<(), String>;
}

/// The exact display hint and captured proof for one selected owner.
#[derive(Clone)]
pub(crate) struct PreparedReturn {
    decision: DecisionReturn,
    action: ReturnAction,
}

impl PreparedReturn {
    /// Operator-facing hint resolved by the same resolver used at activation.
    pub(crate) fn action(&self) -> &ReturnAction {
        &self.action
    }

    pub(crate) fn hint(&self) -> &ReturnActionHint {
        self.action.hint()
    }

    pub(crate) fn owner(&self) -> &InboxOwnerKey {
        self.decision.owner()
    }
}

impl std::fmt::Debug for PreparedReturn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedReturn")
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

/// Result of one explicit activation attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ActivationOutcome {
    action: ReturnAction,
    receipt: DispatchReceipt,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DispatchReceipt {
    /// One explicit locate call reached the sink successfully.
    Located { message: String },
    /// One explicit copy-only call reached the sink successfully.
    CopyReviewedResume,
    /// No explicit action was valid at confirmation time; fallback only.
    NotDispatched,
    /// The single dispatch call was attempted and its sink reported failure.
    Failed { message: String },
}

impl ActivationOutcome {
    pub(crate) fn action(&self) -> &ReturnAction {
        &self.action
    }

    pub(crate) fn receipt(&self) -> &DispatchReceipt {
        &self.receipt
    }

    pub(crate) fn dispatched(&self) -> bool {
        matches!(
            self.receipt,
            DispatchReceipt::Located { .. } | DispatchReceipt::CopyReviewedResume
        )
    }

    /// Copy-only resume text, available only when an explicit copy dispatch
    /// succeeded. Callers must deliver it to the UI clipboard path and must
    /// never execute it.
    pub(crate) fn reviewed_copy_command(&self) -> Option<&str> {
        if self.receipt == DispatchReceipt::CopyReviewedResume {
            self.action.reviewed_resume_command()
        } else {
            None
        }
    }
}

/// Resolve the selected exact owner on demand and produce the shared hint and
/// captured proof. Call only from the selected-row resolution/activation path,
/// never while rendering. This function never calls an action sink.
pub(crate) fn prepare_selected(
    item: &InboxItem,
    proof: &impl ReturnProof,
) -> PreparedReturn {
    let decision = resolve_selected(&item.scope, proof);
    let action = action_from_decision(item, &decision);
    PreparedReturn { decision, action }
}

/// Production preparation through ER-05's read-only route proof (`focus =
/// false`). The authority is only consulted for this exact selected owner.
pub(crate) fn prepare_selected_with_authority(
    item: &InboxItem,
    authority: Option<&SourceAuthority>,
) -> PreparedReturn {
    prepare_selected(item, &Er05RouteProof::new(authority))
}

/// Explicitly activate the previously resolved selected owner. Revalidate the
/// exact owner and a fresh proof through A8, then invoke the sink at most once
/// for a verified locate or validated copy-only fallback. Everything else
/// returns the resolver's evidence-backed fallback without dispatching.
pub(crate) fn activate_selected(
    prepared: &PreparedReturn,
    selected: &InboxItem,
    proof: &impl ReturnProof,
    sink: &mut impl ReturnActionSink,
) -> ActivationOutcome {
    // A8 recheck rejects owner change before probing, rejects revoked/stale or
    // replaced targets on a fresh proof, and keeps workers unsupported.
    let confirmed = prepared.decision.recheck_scope(&selected.scope, proof);
    let action = action_from_decision(selected, &confirmed);
    match action.kind() {
        ReturnActionKind::Locate if action.offers_locate() => {
            let Some(owner) = action.owner().cloned() else {
                return ActivationOutcome::new(action, DispatchReceipt::NotDispatched);
            };
            match sink.locate(&owner) {
                Ok(message) => {
                    ActivationOutcome::new(action, DispatchReceipt::Located { message })
                }
                Err(message) => ActivationOutcome::new(action, DispatchReceipt::Failed { message }),
            }
        }
        ReturnActionKind::CopyReviewedResume if action.offers_copy_fallback() => {
            let (Some(owner), Some(command)) = (
                action.owner().cloned(),
                action.reviewed_resume_command(),
            ) else {
                return ActivationOutcome::new(action, DispatchReceipt::NotDispatched);
            };
            if !reviewed_resume_command_is_safe(&owner, command) {
                let fallback = resolve_return_action(selected, None);
                return ActivationOutcome::new(fallback, DispatchReceipt::NotDispatched);
            }
            let command = command.to_owned();
            match sink.copy_reviewed_resume(&owner, &command) {
                Ok(()) => {
                    ActivationOutcome::new(action, DispatchReceipt::CopyReviewedResume)
                }
                Err(message) => ActivationOutcome::new(action, DispatchReceipt::Failed { message }),
            }
        }
        _ => ActivationOutcome::new(action, DispatchReceipt::NotDispatched),
    }
}

/// Production activation through the current source authority.
pub(crate) fn activate_selected_with_authority(
    prepared: &PreparedReturn,
    selected: &InboxItem,
    authority: Option<&SourceAuthority>,
    sink: &mut impl ReturnActionSink,
) -> ActivationOutcome {
    activate_selected(prepared, selected, &Er05RouteProof::new(authority), sink)
}

impl ActivationOutcome {
    fn new(action: ReturnAction, receipt: DispatchReceipt) -> Self {
        Self { action, receipt }
    }
}

/// Production sink: reuses the existing native locator for locate and keeps
/// the reviewed copy-only command for the UI's explicit clipboard path. It
/// never writes a clipboard itself and never executes resume text.
pub(crate) struct ExistingRouteActionSink<'a> {
    authority: Option<&'a SourceAuthority>,
    copy_delivery: Option<String>,
}

impl<'a> ExistingRouteActionSink<'a> {
    pub(crate) fn new(authority: Option<&'a SourceAuthority>) -> Self {
        Self {
            authority,
            copy_delivery: None,
        }
    }

    /// Take the reviewed command accepted by an explicit copy activation so
    /// the UI can deliver it through the existing clipboard queue.
    pub(crate) fn take_copy_command(&mut self) -> Option<String> {
        self.copy_delivery.take()
    }
}

impl ReturnActionSink for ExistingRouteActionSink<'_> {
    fn locate(&mut self, owner: &InboxOwnerKey) -> Result<String, String> {
        let anchor = WorkAnchor {
            source: owner.source_id.clone(),
            session: owner.session_id.clone(),
            worker: owner.worker_id.clone(),
            turn: None,
        };
        let route = NativeRoute::bind(&anchor, self.authority)?;
        route.locate()
    }

    fn copy_reviewed_resume(
        &mut self,
        owner: &InboxOwnerKey,
        command: &str,
    ) -> Result<(), String> {
        if !reviewed_resume_command_is_safe(owner, command) {
            return Err(
                "The reviewed resume command did not match this exact owner; nothing was copied."
                    .into(),
            );
        }
        self.copy_delivery = Some(command.to_owned());
        Ok(())
    }
}

fn action_from_decision(item: &InboxItem, decision: &DecisionReturn) -> ReturnAction {
    let action = decision.action();
    let resolution = ReturnResolution::new(
        Some(decision.owner().clone()),
        decision.native_return(),
        action.message(),
        action.reviewed_resume_command(),
    );
    resolve_return_action(item, Some(&resolution))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::evidence_contracts::{
        EvidenceReferenceKind, EvidenceReferenceRole,
    };
    use agenturm_kernel::exception_candidates::{
        ExceptionCandidateId, ExceptionCategory, ExceptionIdentityAnchor, ExceptionKind,
        ExceptionScope,
    };
    use agenturm_kernel::work_summary::FactRef;
    use agenturm_ui::evidence_inbox::{
        InboxAction, InboxActionKind, InboxActionTarget, InboxFact, InboxNativeReturn,
    };
    use agenturm_ui::ResumeRuntime;

    use crate::discovery::AuthorizedSource;
    use crate::workflow_route::decision_return::ReturnProofOutcome;
    use crate::workflow_route::{LiveTarget, RouteState, StaleReason};

    use std::cell::{Cell, RefCell};

    const SOURCE: &str = "harness.codex.local";
    const SESSION: &str = "session-22";
    const WORKER: &str = "worker-canary-7a2b";
    const TASK: &str = "Payments retry";
    const OWNER_LABEL: &str = "payments · Codex";
    const REASON: &str = "Waiting for approval";
    const LATEST_FACT: &str = "Approval request awaiting response";
    const TIME_LABEL: &str = "2026-12-30 09:00:00";

    struct MockProof {
        outcome: RefCell<ReturnProofOutcome>,
        calls: Cell<usize>,
    }

    impl MockProof {
        fn new(outcome: ReturnProofOutcome) -> Self {
            Self {
                outcome: RefCell::new(outcome),
                calls: Cell::new(0),
            }
        }

        fn set(&self, outcome: ReturnProofOutcome) {
            *self.outcome.borrow_mut() = outcome;
        }

        fn calls(&self) -> usize {
            self.calls.get()
        }
    }

    impl ReturnProof for MockProof {
        fn proof_for(&self, _owner: &InboxOwnerKey) -> ReturnProofOutcome {
            self.calls.set(self.calls.get() + 1);
            self.outcome.borrow().clone()
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    enum SinkCall {
        Locate(InboxOwnerKey),
        Copy {
            owner: InboxOwnerKey,
            command: String,
            executed: bool,
        },
    }

    #[derive(Default)]
    struct MockSink {
        calls: Vec<SinkCall>,
        locate_error: Option<String>,
        copy_error: Option<String>,
    }

    impl MockSink {
        fn calls(&self) -> &[SinkCall] {
            &self.calls
        }

        fn len(&self) -> usize {
            self.calls.len()
        }
    }

    impl ReturnActionSink for MockSink {
        fn locate(&mut self, owner: &InboxOwnerKey) -> Result<String, String> {
            self.calls.push(SinkCall::Locate(owner.clone()));
            match &self.locate_error {
                Some(message) => Err(message.clone()),
                None => Ok("Selected tmux pane. Respond in the agent terminal.".into()),
            }
        }

        fn copy_reviewed_resume(
            &mut self,
            owner: &InboxOwnerKey,
            command: &str,
        ) -> Result<(), String> {
            self.calls.push(SinkCall::Copy {
                owner: owner.clone(),
                command: command.to_owned(),
                // The sink contract has no execute operation; resume text is
                // copy-only and is never run.
                executed: false,
            });
            match &self.copy_error {
                Some(message) => Err(message.clone()),
                None => Ok(()),
            }
        }
    }

    fn scope(source: &str, session: &str, worker: Option<&str>) -> ExceptionScope {
        ExceptionScope {
            source_id: agenturm_kernel::ExtensionId::parse(source).unwrap(),
            session_id: Some(session.to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: Some("turn-1".into()),
        }
    }

    fn owner(source: &str, session: &str, worker: Option<&str>) -> InboxOwnerKey {
        InboxOwnerKey::new(source, session, worker)
    }

    fn item_for(scope: &ExceptionScope) -> InboxItem {
        let fact_ref = FactRef {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
            operation_id: None,
            event_id: "pending-event".into(),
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
                    event_id: "pending-event".into(),
                    revision: 0,
                },
            },
            category: ExceptionCategory::NeedsResponse,
            kind: ExceptionKind::PendingRequest,
            scope: scope.clone(),
            task: TASK.into(),
            owner: OWNER_LABEL.into(),
            reason: REASON.into(),
            latest_fact: InboxFact {
                kind: EvidenceReferenceKind::Request,
                role: EvidenceReferenceRole::Primary,
                summary: LATEST_FACT.into(),
                fact: Some(fact_ref),
                observed_at_unix_ns: Some(1_798_621_200_000_000_000),
                human_time: TIME_LABEL.into(),
            },
            action: InboxAction {
                kind: InboxActionKind::VerifiedNativeReturn,
                label: "Return to the agent".into(),
                target: InboxActionTarget::VerifiedNativeReturn {
                    scope: scope.clone(),
                },
                copy_only: false,
                recheck_before_handoff: true,
            },
            notes: Vec::new(),
            route_note: None,
            human_time: TIME_LABEL.into(),
            observed_at_unix_ns: Some(1_798_621_200_000_000_000),
            snapshot_id: Some(ReadSnapshot::from(7)),
            coverage_partial: false,
            evidence_truncated: false,
            evidence: Vec::new(),
            technical_references: Vec::new(),
            native_return: InboxNativeReturn::Unknown,
        }
    }

    fn live_target(start: u64) -> LiveTarget {
        LiveTarget {
            pane: "%3".into(),
            pane_pid: 80,
            process_pid: 100,
            process_start: start,
        }
    }

    fn locate_proof(start: u64) -> ReturnProofOutcome {
        ReturnProofOutcome::Route(RouteState::VerifiedLiveTarget {
            target: live_target(start),
        })
    }

    fn copy_proof(runtime: ResumeRuntime) -> ReturnProofOutcome {
        ReturnProofOutcome::Route(RouteState::SafeResumeCopyFallback { runtime })
    }

    fn assert_fallback_has_evidence(action: &ReturnAction, message_part: &str) {
        assert_eq!(action.kind(), ReturnActionKind::Fallback);
        assert!(!action.is_dispatchable());
        assert!(!action.hint().dispatchable);
        let message = action.fallback_message().expect("fallback message");
        assert!(
            message.contains(message_part),
            "fallback message {message:?} did not contain {message_part:?}"
        );
        let evidence = action.evidence();
        assert!(evidence.is_meaningful());
        assert_eq!(evidence.task, TASK);
        assert_eq!(evidence.owner, OWNER_LABEL);
        assert_eq!(evidence.reason, REASON);
        assert_eq!(evidence.latest_fact, LATEST_FACT);
        assert_eq!(evidence.recorded_time, TIME_LABEL);
    }

    #[test]
    fn decision_dispatch_locate_dispatches_exactly_once_for_supported_owner() {
        let selected = scope(SOURCE, SESSION, None);
        let item = item_for(&selected);
        let expected_owner = owner(SOURCE, SESSION, None);
        let proof = MockProof::new(locate_proof(5));

        // Display resolution is read-only for the sink: no focus, copy or
        // execution happens while preparing the hint.
        let prepared = prepare_selected(&item, &proof);
        assert_eq!(prepared.action().kind(), ReturnActionKind::Locate);
        assert!(prepared.action().offers_locate());
        assert!(prepared.hint().dispatchable);
        assert_eq!(prepared.hint().label, "Return to the agent");
        assert_eq!(prepared.action().owner(), Some(&expected_owner));
        assert_eq!(proof.calls(), 1);
        let mut sink = MockSink::default();
        assert_eq!(sink.len(), 0);

        // Explicit activation rechecks the exact owner/proof and reaches the
        // sink exactly once with the verified locate path only.
        let outcome = activate_selected(&prepared, &item, &proof, &mut sink);
        assert!(outcome.dispatched());
        assert_eq!(outcome.receipt(), &DispatchReceipt::Located {
            message: "Selected tmux pane. Respond in the agent terminal.".into(),
        });
        assert_eq!(outcome.action().kind(), ReturnActionKind::Locate);
        assert_eq!(
            sink.calls(),
            &[SinkCall::Locate(expected_owner.clone())]
        );
        assert_eq!(proof.calls(), 2);
        assert!(outcome.reviewed_copy_command().is_none());
    }

    #[test]
    fn decision_dispatch_copy_fallback_dispatches_exactly_once_and_never_executes() {
        let selected = scope(SOURCE, SESSION, None);
        let item = item_for(&selected);
        let expected_owner = owner(SOURCE, SESSION, None);
        let proof = MockProof::new(copy_proof(ResumeRuntime::Codex));

        let prepared = prepare_selected(&item, &proof);
        assert_eq!(
            prepared.action().kind(),
            ReturnActionKind::CopyReviewedResume
        );
        assert!(!prepared.action().offers_locate());
        assert!(prepared.action().offers_copy_fallback());
        assert_eq!(prepared.hint().label, "Copy resume command");
        assert_eq!(
            prepared.action().reviewed_resume_command(),
            Some("codex resume session-22")
        );
        let debug = format!("{prepared:?}");
        assert!(!debug.contains("codex resume"));
        assert!(!debug.contains(SESSION));
        assert_eq!(proof.calls(), 1);

        let mut sink = MockSink::default();
        let outcome = activate_selected(&prepared, &item, &proof, &mut sink);
        assert!(outcome.dispatched());
        assert_eq!(outcome.receipt(), &DispatchReceipt::CopyReviewedResume);
        assert_eq!(
            outcome.reviewed_copy_command(),
            Some("codex resume session-22")
        );
        assert_eq!(
            sink.calls(),
            &[SinkCall::Copy {
                owner: expected_owner,
                command: "codex resume session-22".into(),
                executed: false,
            }]
        );
        assert_eq!(proof.calls(), 2);
        assert!(
            sink.calls()
                .iter()
                .all(|call| !matches!(call, SinkCall::Copy { executed: true, .. }))
        );
    }

    #[test]
    fn decision_dispatch_dispatches_nothing_after_revocation_or_replaced_target() {
        let selected = scope(SOURCE, SESSION, None);
        let item = item_for(&selected);
        let proof = MockProof::new(locate_proof(5));
        let prepared = prepare_selected(&item, &proof);
        assert!(prepared.action().offers_locate());
        assert_eq!(proof.calls(), 1);
        let mut sink = MockSink::default();

        // The selected target generation was replaced before activation.
        proof.set(locate_proof(6));
        let replaced = activate_selected(&prepared, &item, &proof, &mut sink);
        assert!(!replaced.dispatched());
        assert_eq!(replaced.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(sink.len(), 0);
        assert_fallback_has_evidence(replaced.action(), "replaced");
        assert_eq!(proof.calls(), 2);

        // Explicit proof revocation before activation.
        let proof_again = MockProof::new(locate_proof(5));
        let prepared = prepare_selected(&item, &proof_again);
        proof_again.set(ReturnProofOutcome::Revoked);
        let revoked = activate_selected(&prepared, &item, &proof_again, &mut sink);
        assert!(!revoked.dispatched());
        assert_eq!(revoked.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(sink.len(), 0);
        assert_fallback_has_evidence(revoked.action(), "disappeared");
        assert!(revoked.reviewed_copy_command().is_none());

        // Route denial is likewise revoked and never dispatched.
        let proof_denied = MockProof::new(copy_proof(ResumeRuntime::Codex));
        let prepared = prepare_selected(&item, &proof_denied);
        assert!(prepared.action().offers_copy_fallback());
        proof_denied.set(ReturnProofOutcome::Denied);
        let denied = activate_selected(&prepared, &item, &proof_denied, &mut sink);
        assert!(!denied.dispatched());
        assert_eq!(denied.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(sink.len(), 0);
        assert!(denied.reviewed_copy_command().is_none());
        assert!(denied.action().fallback_message().is_some());

        // A live target vanishing over a previously verified locate revokes
        // instead of silently falling back to copy or dispatching.
        let proof_vanished = MockProof::new(locate_proof(5));
        let prepared = prepare_selected(&item, &proof_vanished);
        proof_vanished.set(copy_proof(ResumeRuntime::Codex));
        let vanished = activate_selected(&prepared, &item, &proof_vanished, &mut sink);
        assert!(!vanished.dispatched());
        assert_eq!(sink.len(), 0);
        assert!(vanished.action().reviewed_resume_command().is_none());
    }

    #[test]
    fn decision_dispatch_dispatches_nothing_after_owner_change_or_for_worker() {
        let selected_a = scope(SOURCE, SESSION, None);
        let item_a = item_for(&selected_a);
        let proof = MockProof::new(locate_proof(5));
        let prepared_a = prepare_selected(&item_a, &proof);
        assert!(prepared_a.action().offers_locate());
        let calls_before_change = proof.calls();
        let mut sink = MockSink::default();

        // A different exact owner is selected before confirmation. A8 rejects
        // the owner change without another proof probe or target guess.
        let selected_b = scope("harness.claude.local", SESSION, None);
        let item_b = item_for(&selected_b);
        let changed = activate_selected(&prepared_a, &item_b, &proof, &mut sink);
        assert!(!changed.dispatched());
        assert_eq!(changed.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(sink.len(), 0);
        assert_eq!(proof.calls(), calls_before_change);
        assert_fallback_has_evidence(changed.action(), "owner changed");

        // Same source/session with a worker is a different owner and never
        // inherits the main-session route.
        let selected_worker = scope(SOURCE, SESSION, Some(WORKER));
        let worker_item = item_for(&selected_worker);
        let worker_changed = activate_selected(&prepared_a, &worker_item, &proof, &mut sink);
        assert!(!worker_changed.dispatched());
        assert_eq!(worker_changed.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(sink.len(), 0);
        assert_eq!(proof.calls(), calls_before_change);
        let debug = format!("{worker_changed:?}");
        assert!(!debug.contains(WORKER));
        assert!(!debug.contains(SESSION));

        // A worker row never resolves a live route and never dispatches even
        // if a proof claims a verified main-session target.
        let worker_proof = MockProof::new(locate_proof(5));
        let prepared_worker = prepare_selected(&worker_item, &worker_proof);
        assert_eq!(worker_proof.calls(), 0);
        assert_fallback_has_evidence(prepared_worker.action(), "worker");
        assert_eq!(
            prepared_worker.action().native_return(),
            &InboxNativeReturn::UnsupportedWorker
        );
        let worker_activation =
            activate_selected(&prepared_worker, &worker_item, &worker_proof, &mut sink);
        assert!(!worker_activation.dispatched());
        assert_eq!(worker_activation.receipt(), &DispatchReceipt::NotDispatched);
        assert_eq!(worker_proof.calls(), 0);
        assert_eq!(sink.len(), 0);
    }

    #[test]
    fn decision_dispatch_presents_meaningful_fallback_with_evidence_for_unavailable_routes() {
        let selected = scope(SOURCE, SESSION, None);
        let item = item_for(&selected);
        let mut sink = MockSink::default();

        for (outcome, expected_message) in [
            (
                ReturnProofOutcome::Unknown,
                "No live terminal route was verified.",
            ),
            (
                ReturnProofOutcome::Route(RouteState::StaleEvidence {
                    reason: StaleReason::TargetVanished,
                }),
                "disappeared",
            ),
            (
                ReturnProofOutcome::Route(RouteState::UnsupportedSource {
                    reason: crate::workflow_route::SourceLimitation::UnsupportedPlugin,
                }),
                "provider",
            ),
        ] {
            let proof = MockProof::new(outcome);
            let prepared = prepare_selected(&item, &proof);
            let activation = activate_selected(&prepared, &item, &proof, &mut sink);
            assert!(!activation.dispatched());
            assert_eq!(activation.receipt(), &DispatchReceipt::NotDispatched);
            assert_eq!(prepared.action(), activation.action());
            let action = prepared.action();
            assert_eq!(action.kind(), ReturnActionKind::Fallback);
            let message = action.fallback_message().expect("fallback message");
            assert!(message.contains(expected_message), "{message:?}");
            assert!(action.evidence().is_meaningful());
            assert!(action.evidence().lines().iter().any(|line| line.contains(TASK)));
        }
        assert_eq!(sink.len(), 0);
    }

    #[test]
    fn decision_dispatch_missing_session_and_saved_only_source_fall_back_with_evidence() {
        let mut missing = scope(SOURCE, SESSION, None);
        missing.session_id = None;
        let missing_item = item_for(&missing);
        let proof = MockProof::new(locate_proof(5));
        let prepared = prepare_selected(&missing_item, &proof);
        assert_eq!(proof.calls(), 0);
        assert_eq!(prepared.action().kind(), ReturnActionKind::Fallback);
        assert!(prepared.action().fallback_message().is_some());
        assert!(prepared.action().evidence().is_meaningful());
        let mut sink = MockSink::default();
        let outcome = activate_selected(&prepared, &missing_item, &proof, &mut sink);
        assert!(!outcome.dispatched());
        assert_eq!(sink.len(), 0);

        // Production helper with no configured source binding: explicit
        // unknown fallback, no probe and no dispatch.
        let authority = SourceAuthority {
            follow: None,
            sources: Vec::new(),
            codex_home: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let item = item_for(&scope("harness.saved-only", SESSION, None));
        let prepared = prepare_selected_with_authority(&item, Some(&authority));
        assert_eq!(prepared.action().kind(), ReturnActionKind::Fallback);
        assert!(prepared.action().fallback_message().is_some());
        assert!(prepared.action().evidence().is_meaningful());
        let mut production_sink = ExistingRouteActionSink::new(Some(&authority));
        let outcome =
            activate_selected_with_authority(&prepared, &item, Some(&authority), &mut production_sink);
        assert!(!outcome.dispatched());
        assert!(production_sink.take_copy_command().is_none());

        // Configured source without a unique binding remains unknown too.
        let configured_unrelated = SourceAuthority {
            follow: None,
            sources: vec![AuthorizedSource {
                source_id: "harness.other".into(),
                plugin_id: agenturm_runtime::CODEX_PLUGIN_ID.into(),
                source_root: std::path::PathBuf::new(),
            }],
            codex_home: None,
            provider_display_names: Default::default(),
            roster_formats: Default::default(),
        };
        let prepared = prepare_selected_with_authority(&item, Some(&configured_unrelated));
        assert_eq!(prepared.action().kind(), ReturnActionKind::Fallback);
        assert!(prepared.action().fallback_message().is_some());
    }

    #[test]
    fn decision_dispatch_production_copy_sink_never_executes_resume_text() {
        let expected = owner(SOURCE, SESSION, None);
        let mut sink = ExistingRouteActionSink::new(None);
        sink.copy_reviewed_resume(&expected, "codex resume session-22")
            .unwrap();
        assert_eq!(
            sink.take_copy_command().as_deref(),
            Some("codex resume session-22")
        );
        assert!(sink.take_copy_command().is_none());

        // Mismatched or executable-looking text is rejected without running or
        // retaining anything.
        for invalid in [
            "codex resume other-session",
            "codex resume session-22; touch /tmp/agenturm-should-not-exist",
            "sh -c codex resume session-22",
        ] {
            assert!(sink.copy_reviewed_resume(&expected, invalid).is_err());
            assert!(sink.take_copy_command().is_none());
        }
        assert!(!std::path::Path::new("/tmp/agenturm-should-not-exist").exists());
    }

    #[test]
    fn decision_dispatch_sink_failure_is_reported_after_single_attempt() {
        let selected = scope(SOURCE, SESSION, None);
        let item = item_for(&selected);
        let proof = MockProof::new(locate_proof(5));
        let prepared = prepare_selected(&item, &proof);
        let mut sink = MockSink {
            locate_error: Some("No unique live tmux pane was verified.".into()),
            ..MockSink::default()
        };
        let outcome = activate_selected(&prepared, &item, &proof, &mut sink);
        assert!(!outcome.dispatched());
        assert_eq!(
            outcome.receipt(),
            &DispatchReceipt::Failed {
                message: "No unique live tmux pane was verified.".into()
            }
        );
        assert_eq!(sink.len(), 1);
        assert!(matches!(sink.calls(), [SinkCall::Locate(_)]));
    }
}
