//! Typed contextual action attached to a recorded session Overview.
//!
//! The application projection owns evidence selection and target identity;
//! this module owns only the bounded display/action contract the workspace
//! shell uses when the shared `Enter` key opens the exact local evidence.
//! Plain action labels never carry raw identifiers or private content.

use agenturm_kernel::ReadSnapshot;

/// What exact evidence the contextual action opens.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverviewActionTargetKind {
    Incident,
    Request,
    Operation,
    Check,
    Change,
    Outcome,
}

impl OverviewActionTargetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incident => "incident",
            Self::Request => "request",
            Self::Operation => "operation",
            Self::Check => "check",
            Self::Change => "change",
            Self::Outcome => "outcome",
        }
    }
}

/// How far local metadata navigation may go. Denied and private locally
/// scoped targets select only the local metadata row and references; they
/// never trigger private detail, prompt, command or output reveal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverviewActionLocality {
    LocalMetadata,
    PrivateLocal,
    DeniedLocal,
}

/// Exact identity of the evidence behind the displayed Overview action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverviewActionTarget {
    pub kind: OverviewActionTargetKind,
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
    pub snapshot_id: Option<ReadSnapshot>,
    pub observed_at_unix_ns: Option<u64>,
    pub occurrence: Option<u32>,
    pub operation_label: Option<String>,
    pub cause_label: Option<String>,
}

impl OverviewActionTarget {
    /// A target is usable only on the exact recorded snapshot that produced it.
    pub fn matches_snapshot(&self, snapshot: ReadSnapshot) -> bool {
        self.snapshot_id == Some(snapshot)
    }
}

/// One displayed contextual action bound to one exact local evidence target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverviewAction {
    pub key: &'static str,
    pub label: &'static str,
    pub target: OverviewActionTarget,
    pub locality: OverviewActionLocality,
    pub local_reason: Option<&'static str>,
}

/// Match one Work log row against an Overview action target.
///
/// Rank 0 is an exact source/session/worker + event/revision match (optionally
/// confirming operation identity); rank 1 is the conservative operation+turn
/// fallback for evidence whose exact signal event is not stored on the row
/// (for example a merged check fact). The exact event always wins when both
/// rows exist on the page. Missing optional identity on an exact fact is never
/// fabricated.
pub fn work_log_target_match_rank(
    entry: &crate::work_log::WorkLogEntry,
    target: &OverviewActionTarget,
) -> Option<u8> {
    let id = &entry.id;
    if id.source_id != target.source_id
        || id.session_id != target.session_id
        || id.worker_id != target.worker_id
    {
        return None;
    }
    let operation_matches = match (&target.operation_id, &id.operation_id) {
        (Some(expected), Some(actual)) => expected == actual,
        (None, None) => true,
        _ => false,
    };
    if !operation_matches {
        return None;
    }
    let event_matches = (id.invocation.event_id == target.event_id
        && id.invocation.revision == target.revision)
        || id.result.as_ref().is_some_and(|result| {
            result.event_id == target.event_id && result.revision == target.revision
        });
    if event_matches {
        if let (Some(expected), Some(actual)) = (&target.turn_id, &id.turn_id)
            && expected != actual
        {
            return None;
        }
        return Some(0);
    }
    if target.operation_id.is_some() && target.turn_id == id.turn_id {
        return Some(1);
    }
    None
}
