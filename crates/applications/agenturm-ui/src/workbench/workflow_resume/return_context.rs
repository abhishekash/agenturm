#![allow(dead_code)]
//! Origin context preserved across a native-return handoff.
//!
//! Returning from a request detail must restore the exact originating review
//! selection, filter, scroll position and snapshot. A late response may only
//! be accepted while the receiver and current owner still match that exact
//! origin; otherwise it is rejected instead of appearing under a new owner.

use super::super::{RequestEntry, WorkAnchor};
use agenturm_kernel::ReadSnapshot;

/// Why a late handoff response or restore did not match the origin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReturnRejection {
    DifferentReceiver,
    DifferentOwner,
    ChangedRequest,
    ChangedHistory,
    ChangedSnapshot,
}

impl ReturnRejection {
    pub fn message(self) -> &'static str {
        match self {
            Self::DifferentReceiver => {
                "The receiver identity changed before this response arrived."
            }
            Self::DifferentOwner => "This response belongs to a different request owner.",
            Self::ChangedRequest => "This request changed before the response arrived.",
            Self::ChangedHistory => "The source history was replaced before the response arrived.",
            Self::ChangedSnapshot => "The source snapshot changed before the response arrived.",
        }
    }
}

/// Exact request occurrence identity used to guard a handoff response.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestHandoffOrigin {
    pub owner: WorkAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub reason: String,
    pub history_identity: Option<String>,
    pub snapshot_id: ReadSnapshot,
}

impl RequestHandoffOrigin {
    pub fn of(request: &RequestEntry) -> Self {
        Self {
            owner: request.owner.clone(),
            event_id: request.event_id.clone(),
            revision: request.revision,
            timestamp: request.timestamp,
            reason: request.reason.clone(),
            history_identity: request.proof.history_identity.clone(),
            snapshot_id: request.proof.snapshot_id,
        }
    }

    pub fn recheck(&self, request: &RequestEntry) -> Result<(), ReturnRejection> {
        if self.owner != request.owner {
            return Err(ReturnRejection::DifferentOwner);
        }
        if self.history_identity != request.proof.history_identity {
            return Err(ReturnRejection::ChangedHistory);
        }
        if self.snapshot_id != request.proof.snapshot_id {
            return Err(ReturnRejection::ChangedSnapshot);
        }
        if self.event_id != request.event_id
            || self.revision != request.revision
            || self.timestamp != request.timestamp
            || self.reason != request.reason
        {
            return Err(ReturnRejection::ChangedRequest);
        }
        Ok(())
    }

    pub fn matches(&self, request: &RequestEntry) -> bool {
        self.recheck(request).is_ok()
    }
}

/// Suspended origin of a request detail: exact request identity plus the
/// review view's selection index, filter state and scroll offset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffReturnContext<F> {
    receiver_identity: Option<String>,
    origin: RequestHandoffOrigin,
    selection: usize,
    filter: F,
    scroll: u16,
}

/// Captured origin values restored when the operator goes Back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoredHandoff<F> {
    pub receiver_identity: Option<String>,
    pub origin: RequestHandoffOrigin,
    pub selection: usize,
    pub filter: F,
    pub scroll: u16,
}

impl<F> HandoffReturnContext<F> {
    pub fn capture(request: &RequestEntry, selection: usize, filter: F, scroll: u16) -> Self {
        Self {
            receiver_identity: None,
            origin: RequestHandoffOrigin::of(request),
            selection,
            filter,
            scroll,
        }
    }

    pub fn with_receiver_identity(mut self, identity: Option<&str>) -> Self {
        self.receiver_identity = identity.map(str::to_owned);
        self
    }

    pub fn receiver_identity(&self) -> Option<&str> {
        self.receiver_identity.as_deref()
    }

    pub fn origin(&self) -> &RequestHandoffOrigin {
        &self.origin
    }

    pub fn selection(&self) -> usize {
        self.selection
    }

    pub fn filter(&self) -> &F {
        &self.filter
    }

    pub fn scroll(&self) -> u16 {
        self.scroll
    }

    /// Accept a late response only while the receiver, current owner and
    /// response request all still match the captured origin.
    pub fn accept_response(
        &self,
        current_receiver_identity: Option<&str>,
        current_request: &RequestEntry,
        response: &RequestEntry,
    ) -> Result<(), ReturnRejection> {
        if self.receiver_identity.as_deref() != current_receiver_identity {
            return Err(ReturnRejection::DifferentReceiver);
        }
        self.origin.recheck(current_request)?;
        self.origin.recheck(response)?;
        Ok(())
    }

    /// Restore the captured selection, filter, scroll offset and snapshot.
    pub fn restore(&self) -> RestoredHandoff<F>
    where
        F: Clone,
    {
        RestoredHandoff {
            receiver_identity: self.receiver_identity.clone(),
            origin: self.origin.clone(),
            selection: self.selection,
            filter: self.filter.clone(),
            scroll: self.scroll,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RequestProof;

    fn request(source: &str, session: &str, event: &str) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: source.into(),
                session: session.into(),
                worker: None,
                turn: Some("turn".into()),
            },
            event_id: event.into(),
            revision: 2,
            timestamp: 10,
            reason: "approval".into(),
            kind: None,
            command: Some("private command".into()),
            seen: false,
            proof: RequestProof {
                history_identity: Some("history-a".into()),
                snapshot_id: 42.into(),
            },
        }
    }

    #[test]
    fn back_restores_selection_filter_scroll_and_snapshot_after_live_changes() {
        let origin = request("harness.codex.local", "session-22", "request-a");
        let context = HandoffReturnContext::capture(&origin, 3usize, "needs-review", 7)
            .with_receiver_identity(Some("receiver-a"));
        let restored = context.restore();
        assert_eq!(restored.selection, 3);
        assert_eq!(restored.filter, "needs-review");
        assert_eq!(restored.scroll, 7);
        assert_eq!(restored.origin.snapshot_id, 42.into());
        assert_eq!(
            restored.origin.history_identity.as_deref(),
            Some("history-a")
        );
        assert_eq!(restored.receiver_identity.as_deref(), Some("receiver-a"));
        assert_eq!(restored.origin, RequestHandoffOrigin::of(&origin));
    }

    #[test]
    fn late_response_cannot_appear_under_a_new_owner_or_receiver() {
        let origin = request("harness.codex.local", "session-22", "request-a");
        let context = HandoffReturnContext::capture(&origin, 1usize, "active", 0)
            .with_receiver_identity(Some("receiver-a"));
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &origin),
            Ok(())
        );
        assert_eq!(
            context.accept_response(Some("receiver-b"), &origin, &origin),
            Err(ReturnRejection::DifferentReceiver)
        );
        // Same native session identifier on a different source is a new owner.
        let other_source = request("harness.claude.local", "session-22", "request-a");
        assert_eq!(
            context.accept_response(Some("receiver-a"), &other_source, &origin),
            Err(ReturnRejection::DifferentOwner)
        );
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &other_source),
            Err(ReturnRejection::DifferentOwner)
        );
        // A, then B shown, then A's late response arrives: B is not A's owner.
        let other_request = request("harness.codex.local", "session-22", "request-b");
        assert_eq!(
            context.accept_response(Some("receiver-a"), &other_request, &origin),
            Err(ReturnRejection::ChangedRequest)
        );
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &other_request),
            Err(ReturnRejection::ChangedRequest)
        );
        let mut replaced_history = origin.clone();
        replaced_history.proof.history_identity = Some("history-b".into());
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &replaced_history),
            Err(ReturnRejection::ChangedHistory)
        );
        let mut replaced_snapshot = origin.clone();
        replaced_snapshot.proof.snapshot_id = 43.into();
        assert_eq!(
            context.accept_response(Some("receiver-a"), &origin, &replaced_snapshot),
            Err(ReturnRejection::ChangedSnapshot)
        );
    }
}
