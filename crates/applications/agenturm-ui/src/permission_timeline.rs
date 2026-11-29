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
