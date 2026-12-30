//! A reviewed native resume command for an exact recorded workflow request.

use super::RequestEntry;

mod return_context;

#[allow(unused_imports)]
pub use return_context::{
    HandoffReturnContext, RequestHandoffOrigin, RestoredHandoff, ReturnRejection,
};

const WORKER_REASON: &str =
    "This request belongs to a worker. Its native terminal could not be verified.";
const INVALID_SESSION_REASON: &str =
    "A resume command requires an exact main session with a safe native identifier.";
const STALE_REASON: &str = "This request changed before the resume command was presented.";
const COPY_NOTICE: &str =
    "Copy this resume command only; Agenturm never runs it or approves the request.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResumeRuntime {
    Codex,
    Claude,
}

/// Typed presentation state for a native resume handoff. It describes a safe
/// copy fallback only: no method executes a command or approves a request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResumeHandoffState {
    SafeResumeCopy { command: String },
    UnsupportedWorker,
    InvalidSession,
    StaleEvidence,
}

impl ResumeHandoffState {
    pub fn command(&self) -> Option<&str> {
        match self {
            Self::SafeResumeCopy { command } => Some(command),
            _ => None,
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::SafeResumeCopy { .. } => COPY_NOTICE,
            Self::UnsupportedWorker => WORKER_REASON,
            Self::InvalidSession => INVALID_SESSION_REASON,
            Self::StaleEvidence => STALE_REASON,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkflowResume {
    pub request: RequestEntry,
    pub runtime: ResumeRuntime,
}

impl WorkflowResume {
    /// Why this request cannot present a native resume command. The caller
    /// shows this exact limitation instead of implying the provider supports
    /// a route it does not.
    pub fn unavailable_reason(&self) -> Option<&'static str> {
        match self.state() {
            ResumeHandoffState::UnsupportedWorker => Some(WORKER_REASON),
            ResumeHandoffState::InvalidSession => Some(INVALID_SESSION_REASON),
            ResumeHandoffState::StaleEvidence => Some(STALE_REASON),
            ResumeHandoffState::SafeResumeCopy { .. } => None,
        }
    }

    /// Typed state for this recorded request. The runtime comes from the
    /// host's verified source binding, not from a display label or the
    /// configured source ID's spelling.
    pub fn state(&self) -> ResumeHandoffState {
        let session = &self.request.owner.session;
        if self.request.owner.worker.is_some() {
            return ResumeHandoffState::UnsupportedWorker;
        }
        if session.len() > 200
            || !session
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !session
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        {
            return ResumeHandoffState::InvalidSession;
        }
        let command = match self.runtime {
            ResumeRuntime::Codex => "codex resume",
            ResumeRuntime::Claude => "claude --resume",
        };
        ResumeHandoffState::SafeResumeCopy {
            command: format!("{command} {session}"),
        }
    }

    /// Present the copy fallback only for the exact originating request. A
    /// late response for a replaced owner, history or snapshot stays stale.
    pub fn state_for(&self, origin: &RequestEntry) -> ResumeHandoffState {
        if RequestHandoffOrigin::of(&self.request)
            .recheck(origin)
            .is_err()
        {
            return ResumeHandoffState::StaleEvidence;
        }
        self.state()
    }

    pub(crate) fn command(&self) -> Option<String> {
        self.state().command().map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RequestProof, WorkAnchor};

    #[test]
    fn unavailable_resume_reason_names_the_exact_limitation() {
        let request = |source: &str, session: &str, worker| WorkflowResume {
            request: RequestEntry {
                owner: WorkAnchor {
                    source: source.into(),
                    session: session.into(),
                    worker,
                    turn: None,
                },
                event_id: "request".into(),
                revision: 0,
                timestamp: 1,
                reason: "approval".into(),
                kind: None,
                command: None,
                seen: false,
                proof: RequestProof {
                    history_identity: Some("fixture".into()),
                    snapshot_id: 2.into(),
                },
            },
            runtime: ResumeRuntime::Codex,
        };
        assert_eq!(
            request("harness.codex", "session", Some("worker".into())).unavailable_reason(),
            Some("This request belongs to a worker. Its native terminal could not be verified.")
        );
        assert_eq!(
            request("harness.codex", "--help", None).unavailable_reason(),
            Some("A resume command requires an exact main session with a safe native identifier.")
        );
        assert!(
            request("harness.codex", "session", None)
                .unavailable_reason()
                .is_none()
        );
    }

    #[test]
    fn commands_are_fixed_to_the_verified_native_family_and_safe_session_identifier() {
        let resume = |source: &str, session: &str, worker, runtime| {
            WorkflowResume {
                request: RequestEntry {
                    owner: WorkAnchor {
                        source: source.into(),
                        session: session.into(),
                        worker,
                        turn: Some("turn".into()),
                    },
                    event_id: "request".into(),
                    revision: 0,
                    timestamp: 1,
                    reason: "approval".into(),
                    kind: None,
                    command: None,
                    seen: false,
                    proof: RequestProof {
                        history_identity: Some("fixture".into()),
                        snapshot_id: 2.into(),
                    },
                },
                runtime,
            }
            .command()
        };
        assert_eq!(
            resume("harness.claude", "ab-09_cd", None, ResumeRuntime::Claude).as_deref(),
            Some("claude --resume ab-09_cd")
        );
        assert_eq!(
            resume(
                "harness.codex.worktree",
                "scope:id-09",
                None,
                ResumeRuntime::Codex
            )
            .as_deref(),
            Some("codex resume scope:id-09")
        );
        for session in ["", "--help", "1;pwd", "one two", "line\nnext"] {
            assert!(resume("harness.codex", session, None, ResumeRuntime::Codex).is_none());
        }
        assert_eq!(
            resume("source.opaque", "session", None, ResumeRuntime::Codex).as_deref(),
            Some("codex resume session")
        );
        assert!(
            resume(
                "harness.codex",
                "session",
                Some("worker".into()),
                ResumeRuntime::Codex
            )
            .is_none()
        );
    }

    fn request(source: &str, session: &str, event: &str) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: source.into(),
                session: session.into(),
                worker: None,
                turn: Some("turn".into()),
            },
            event_id: event.into(),
            revision: 1,
            timestamp: 1,
            reason: "approval".into(),
            kind: None,
            command: None,
            seen: false,
            proof: RequestProof {
                history_identity: Some("fixture".into()),
                snapshot_id: 9.into(),
            },
        }
    }

    #[test]
    fn handoff_state_is_typed_explicit_and_never_an_execution() {
        let current = request("harness.codex.fixture", "session-22", "request-a");
        let resume = |request: RequestEntry, runtime| WorkflowResume { request, runtime };
        let safe = resume(current.clone(), ResumeRuntime::Claude).state();
        assert_eq!(safe.command(), Some("claude --resume session-22"));
        assert!(safe.message().contains("Copy"));
        assert!(safe.message().contains("never runs"));

        let worker = request("harness.codex.fixture", "session-22", "request-a");
        let mut worker = worker;
        worker.owner.worker = Some("worker-a".into());
        let state = resume(worker, ResumeRuntime::Codex).state();
        assert_eq!(state, ResumeHandoffState::UnsupportedWorker);
        assert_eq!(state.command(), None);
        assert!(state.message().contains("worker"));

        let invalid = request("harness.codex.fixture", "--help", "request-a");
        let state = resume(invalid, ResumeRuntime::Codex).state();
        assert_eq!(state, ResumeHandoffState::InvalidSession);
        assert_eq!(state.command(), None);

        // Exact origin recheck: a different source/session/history/snapshot
        // or event/revision is stale evidence instead of a new-owner command.
        let exact = resume(current.clone(), ResumeRuntime::Codex).state_for(&current);
        assert_eq!(exact.command(), Some("codex resume session-22"));
        for changed in [
            request("harness.claude.fixture", "session-22", "request-a"),
            request("harness.codex.fixture", "session-23", "request-a"),
            request("harness.codex.fixture", "session-22", "request-b"),
        ] {
            assert_eq!(
                resume(current.clone(), ResumeRuntime::Codex).state_for(&changed),
                ResumeHandoffState::StaleEvidence
            );
            assert_eq!(
                resume(changed.clone(), ResumeRuntime::Codex).state_for(&current),
                ResumeHandoffState::StaleEvidence
            );
        }
        let mut changed_history = current.clone();
        changed_history.proof.history_identity = Some("other".into());
        assert_eq!(
            resume(current.clone(), ResumeRuntime::Codex).state_for(&changed_history),
            ResumeHandoffState::StaleEvidence
        );
        let mut changed_snapshot = current.clone();
        changed_snapshot.proof.snapshot_id = 10.into();
        assert_eq!(
            resume(current.clone(), ResumeRuntime::Codex).state_for(&changed_snapshot),
            ResumeHandoffState::StaleEvidence
        );
    }

    #[test]
    fn returning_restores_origin_context_and_rejects_a_late_response_for_an_old_owner() {
        let origin = request("harness.codex.fixture", "session-22", "request-a");
        let context = HandoffReturnContext::capture(&origin, 4usize, "review-filter", 11)
            .with_receiver_identity(Some("receiver-a"));
        let restored = context.restore();
        assert_eq!(restored.selection, 4);
        assert_eq!(restored.filter, "review-filter");
        assert_eq!(restored.scroll, 11);
        assert_eq!(restored.origin.snapshot_id, 9.into());
        assert_eq!(restored.origin, RequestHandoffOrigin::of(&origin));
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &origin),
            Ok(())
        );
        // Two identical sessions on different sources are distinct owners.
        let same_session_other_source =
            request("harness.claude.fixture", "session-22", "request-a");
        assert_eq!(
            context.accept_response(Some("receiver-a"), &same_session_other_source, &origin),
            Err(ReturnRejection::DifferentOwner)
        );
        assert_eq!(
            context.accept_response(Some("receiver-b"), &origin, &origin),
            Err(ReturnRejection::DifferentReceiver)
        );
    }
}
