//! Display metadata and exact read provenance for recorded permission events.

use agenturm_kernel::MetricRow;

use crate::{RequestEntry, RequestProof, WorkAnchor};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermissionRoute {
    pub owner: WorkAnchor,
    pub request: Option<RequestEntry>,
    pub proof: RequestProof,
    pub live: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionEventKind {
    Request,
    Decision,
    Closure,
    Outcome,
}

/// An observation occurrence under one verified history, not permission to
/// reveal private content or to operate the source's terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PermissionEventRef {
    pub owner: WorkAnchor,
    pub event_id: String,
    pub revision: u32,
    pub proof: RequestProof,
}

#[derive(Clone, Debug)]
pub struct PermissionEvent {
    pub reference: PermissionEventRef,
    pub linked_request: Option<PermissionEventRef>,
    pub linked_decision: Option<PermissionEventRef>,
    pub kind: PermissionEventKind,
    pub timestamp: u64,
    pub label: String,
    pub fields: Vec<MetricRow>,
}

#[derive(Clone, Debug)]
pub struct PermissionTimeline {
    pub events: Vec<PermissionEvent>,
    pub proof: RequestProof,
    pub partial: bool,
}

impl PermissionEvent {
    /// Only sanitized metadata admitted for this view is displayed; a missing
    /// field stays absent rather than being rendered as unknown authority.
    pub fn field(&self, label: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|row| row.label == label)
            .map(|row| row.value.as_str())
    }
}

impl PermissionTimeline {
    /// A request is only pending when this view contains no recorded decision,
    /// closure or outcome linked to its exact event reference. Historical
    /// allow decisions are never interpreted as current authority.
    pub fn is_pending(&self, request: &PermissionEvent) -> bool {
        request.kind == PermissionEventKind::Request
            && !self.events.iter().any(|event| {
                event.kind != PermissionEventKind::Request
                    && event.linked_request.as_ref() == Some(&request.reference)
            })
    }

    pub fn has_decision(&self) -> bool {
        self.events
            .iter()
            .any(|event| event.kind == PermissionEventKind::Decision)
    }

    /// Display order: unresolved recorded requests first, followed by dated
    /// decisions and supporting events. The stored event order is preserved
    /// within each section.
    pub fn display_order(&self) -> Vec<usize> {
        let mut pending = Vec::new();
        let mut rest = Vec::new();
        for (index, event) in self.events.iter().enumerate() {
            if self.is_pending(event) {
                pending.push(index);
            } else {
                rest.push(index);
            }
        }
        pending.extend(rest);
        pending
    }

    pub fn pending_count(&self) -> usize {
        self.events
            .iter()
            .filter(|event| self.is_pending(event))
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::MetricRow;

    fn proof() -> RequestProof {
        RequestProof {
            snapshot_id: 7.into(),
            history_identity: Some("fixture-history".into()),
        }
    }

    fn reference(id: &str) -> PermissionEventRef {
        PermissionEventRef {
            owner: WorkAnchor {
                source: "harness.fixture".into(),
                session: "session".into(),
                worker: None,
                turn: None,
            },
            event_id: id.into(),
            revision: 0,
            proof: proof(),
        }
    }

    fn event(
        id: &str,
        kind: PermissionEventKind,
        linked_request: Option<&str>,
        fields: &[(&str, &str)],
    ) -> PermissionEvent {
        PermissionEvent {
            reference: reference(id),
            linked_request: linked_request.map(reference),
            linked_decision: None,
            kind,
            timestamp: 10,
            label: match kind {
                PermissionEventKind::Request => "Approval requested".into(),
                PermissionEventKind::Decision => "Allowed".into(),
                PermissionEventKind::Closure => "Closed".into(),
                PermissionEventKind::Outcome => "Succeeded".into(),
            },
            fields: fields
                .iter()
                .map(|(label, value)| MetricRow {
                    label: (*label).into(),
                    value: (*value).into(),
                })
                .collect(),
        }
    }

    #[test]
    fn permission_timeline_separates_pending_requests_from_dated_decisions() {
        let request = event(
            "request-1",
            PermissionEventKind::Request,
            None,
            &[("Capability", "shell"), ("Target", "cargo test")],
        );
        let decision = event(
            "decision-1",
            PermissionEventKind::Decision,
            Some("request-1"),
            &[("Capability", "shell")],
        );
        let timeline = PermissionTimeline {
            events: vec![
                request.clone(),
                decision.clone(),
                event(
                    "request-2",
                    PermissionEventKind::Request,
                    None,
                    &[("Capability", "mcp")],
                ),
            ],
            proof: proof(),
            partial: false,
        };
        assert!(timeline.has_decision());
        assert!(
            !timeline.is_pending(&request),
            "linked decision settles request"
        );
        assert_eq!(timeline.pending_count(), 1);
        assert_eq!(timeline.display_order(), vec![2, 0, 1]);
        assert_eq!(timeline.events[0].field("Target"), Some("cargo test"));
        assert_eq!(timeline.events[0].field("Scope"), None);
    }

    #[test]
    fn permission_timeline_history_alone_never_becomes_current_authority() {
        let decision = event(
            "decision-1",
            PermissionEventKind::Decision,
            None,
            &[
                ("Capability", "shell"),
                ("Scope", "Once"),
                ("Origin", "User"),
            ],
        );
        let timeline = PermissionTimeline {
            events: vec![decision],
            proof: proof(),
            partial: false,
        };
        assert_eq!(timeline.pending_count(), 0);
        assert!(timeline.has_decision());
        assert_eq!(
            timeline.events[0].field("Origin"),
            Some("User"),
            "provenance stays labelled as recorded metadata"
        );
        // The timeline contract carries no live authority observation at all.
        assert_eq!(timeline.display_order(), vec![0]);
    }
}
