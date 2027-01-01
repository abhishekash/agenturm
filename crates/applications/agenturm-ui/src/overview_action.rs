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
