//! Provider-neutral work summary contracts.
//!
//! These types describe one bounded summary of recorded developer work for an
//! exact source/session scope. They carry metadata, closed state/result labels
//! and fact references only: no prompt text, command text, private notes, LLM
//! generated prose or provider-specific branches cross this boundary.
//!
//! Fields distinguish evidence that is present from evidence that is absent,
//! unknown, withheld, partial or not applicable. Missing totals, checks and
//! observation times stay explicitly unknown instead of being zero-filled.
//!
//! Compatibility: [`WorkSummary`] is versioned by
//! [`WORK_SUMMARY_CONTRACT_VERSION`]. Fields added after version 1 must be
//! optional or carry a serde default so an older payload still deserializes.
//! Like the other host contracts, unknown fields are rejected rather than
//! silently ignored; a reader that must accept a newer shape requires an
//! explicit contract version decision.

use crate::{
    ExtensionId, Observation, ReadSnapshot, RelationshipKind, is_failure_outcome,
    is_lifecycle_state,
};
use serde::{Deserialize, Serialize};

pub const WORK_SUMMARY_CONTRACT_VERSION: u16 = 1;
pub const MAX_WORK_SUMMARY_TEXT_BYTES: usize = 512;
pub const MAX_WORK_TASK_TITLE_BYTES: usize = 256;
pub const MAX_WORK_SUMMARY_LABEL_BYTES: usize = 128;
pub const MAX_WORK_SUMMARY_CHANGES: usize = 32;
pub const MAX_WORK_SUMMARY_CHECKS: usize = 32;
pub const MAX_WORK_SUMMARY_FACTS: usize = 128;

fn default_contract_version() -> u16 {
    WORK_SUMMARY_CONTRACT_VERSION
}

/// Convert a recorded nanosecond timestamp into a known time. The admitted
/// contracts use zero when a source did not record a usable timestamp.
pub fn recorded_time(unix_ns: u64) -> Option<u64> {
    (unix_ns != 0).then_some(unix_ns)
}

/// A typed value that keeps absence and incomplete evidence distinct.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum SummaryValue<T> {
    /// The retained evidence establishes this value.
    Known(T),
    /// The scope or a complete page establishes that this is not present.
    Absent,
    /// Evidence is missing, unreported or not available for this scope.
    Unknown,
    /// Evidence exists, but disclosure is withheld at this boundary.
    Withheld,
    /// A retained value is available, but evidence coverage is incomplete.
    Partial(T),
    /// This field does not apply to the retained evidence shape.
    NotApplicable,
}

// Manual default keeps `SummaryValue<T>` defaultable without requiring `T: Default`.
#[allow(clippy::derivable_impls)]
impl<T> Default for SummaryValue<T> {
    fn default() -> Self {
        Self::Unknown
    }
}

impl<T> SummaryValue<T> {
    pub fn known(&self) -> Option<&T> {
        match self {
            Self::Known(value) | Self::Partial(value) => Some(value),
            Self::Absent | Self::Unknown | Self::Withheld | Self::NotApplicable => None,
        }
    }

    pub fn is_known(&self) -> bool {
        matches!(self, Self::Known(_))
    }

    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> SummaryValue<U> {
        match self {
            Self::Known(value) => SummaryValue::Known(map(value)),
            Self::Absent => SummaryValue::Absent,
            Self::Unknown => SummaryValue::Unknown,
            Self::Withheld => SummaryValue::Withheld,
            Self::Partial(value) => SummaryValue::Partial(map(value)),
            Self::NotApplicable => SummaryValue::NotApplicable,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSessionKey {
    pub source_id: ExtensionId,
    pub session_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TurnWorkerKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SummaryAnchor {
    pub source_session: SourceSessionKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_worker: Option<TurnWorkerKey>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSummaryScope {
    pub source_session: SourceSessionKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_worker: Option<TurnWorkerKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
}

/// Exact reference to one admitted fact. Revision and time belong to the
/// source-scoped event, not to the summary that cites it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FactRef {
    pub source_id: ExtensionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub event_id: String,
    pub revision: u32,
    /// `None` means the source did not record a usable time.
    #[serde(default)]
    pub observed_at_unix_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
}

impl FactRef {
    pub fn from_observation(row: &Observation, snapshot_id: Option<ReadSnapshot>) -> Self {
        Self {
            source_id: row.harness_id.clone(),
            session_id: row.identity.session_id.clone(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: row.identity.turn_id.clone(),
            operation_id: row.identity.operation_id.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
            observed_at_unix_ns: recorded_time(row.observed_at_unix_ns),
            snapshot_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrigin {
    OperatorTask,
    NativeTitle,
    RecordedSessionTitle,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkTaskReference {
    pub task_id: u64,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_unix_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<SummaryAnchor>,
}

/// Human-authored or recorded task metadata. Private notes and briefs are
/// deliberately outside this summary contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkTask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub origin: TaskOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<WorkTaskReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// Reuses the admitted lifecycle state vocabulary and failure classification.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedLifecycle {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

impl RecordedLifecycle {
    pub fn has_known_state(&self) -> bool {
        is_lifecycle_state(&self.state)
    }

    pub fn is_failure(&self) -> bool {
        is_failure_outcome(&self.state)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RelationshipSummary {
    pub parent_session_id: String,
    pub kind: RelationshipKind,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSessionSummary {
    pub recorded_state: SummaryValue<RecordedLifecycle>,
    pub relationship: SummaryValue<RelationshipSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_unix_ns: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TurnWorkerSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub recorded_turns: SummaryValue<u64>,
    pub state: SummaryValue<RecordedLifecycle>,
    pub latest_evidence: SummaryValue<FactRef>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkActionKind {
    UserRequest,
    Session,
    Activity,
    Command,
    FileOperation,
    FileEdit,
    FileChange,
    Verification,
    Mcp,
    Delegation,
    Permission,
    PullRequest,
    Lifecycle,
    Diagnostic,
    Tool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionResult {
    Started,
    Succeeded,
    Passed,
    Failed,
    Interrupted,
    Completed,
    Recorded,
    Denied,
    Unknown,
}

impl ActionResult {
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted | Self::Denied)
    }
}

/// One meaningful recorded action. `label` is a bounded neutral description,
/// never raw prompt, command or tool payload text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActionSummary {
    pub kind: WorkActionKind,
    pub result: ActionResult,
    pub label: String,
    pub fact: FactRef,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingRequestReason {
    Approval,
    UserInput,
    Recorded,
}

/// Metadata for one pending human request. The optional display command on
/// the UI request type is intentionally absent from this summary contract.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PendingRequestSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::native_review::NativeRequestKind>,
    pub reason: PendingRequestReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<bool>,
    pub fact: FactRef,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeEvidence {
    /// Retained edit counts reported by the source; not verified disk state.
    ReportedEdit,
    /// A reported target count from a patch record; files are not verified writes.
    ReportedTarget,
    AttemptedFileOperation,
    VerifiedMutation,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedChangeFact {
    pub evidence: ChangeEvidence,
    pub added: SummaryValue<u64>,
    pub updated: SummaryValue<u64>,
    pub deleted: SummaryValue<u64>,
    pub moved: SummaryValue<u64>,
    pub files: SummaryValue<u64>,
    pub fact: FactRef,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedChangesSummary {
    pub records_total: SummaryValue<u64>,
    pub added: SummaryValue<u64>,
    pub updated: SummaryValue<u64>,
    pub deleted: SummaryValue<u64>,
    pub moved: SummaryValue<u64>,
    pub reported_targets: SummaryValue<u64>,
    pub records: Vec<ReportedChangeFact>,
    pub records_truncated: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    Passed,
    Failed,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckFact {
    pub category: String,
    pub result: CheckResult,
    pub fact: FactRef,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Passed,
    Failed,
    Stale,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationSummary {
    pub status: VerificationStatus,
    pub checks_total: SummaryValue<u64>,
    pub failed_checks: SummaryValue<u64>,
    pub checks: Vec<CheckFact>,
    pub checks_truncated: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeState {
    Running,
    Completed,
    Failed,
    Interrupted,
    Paused,
    Unknown,
}

impl OutcomeState {
    pub fn from_recorded_state(state: &str) -> Self {
        match state {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "interrupted" => Self::Interrupted,
            "paused" => Self::Paused,
            _ => Self::Unknown,
        }
    }

    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::Interrupted)
    }
}

/// The latest recorded agent outcome. Verification is a separate field.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeSummary {
    pub state: OutcomeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    pub fact: FactRef,
}

/// One reported aggregate over retained records. Missing counters stay
/// unknown; partial reporting never becomes an exact total.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SummaryTotal {
    pub value: SummaryValue<u64>,
    pub reported: u64,
    pub total: u64,
}

impl SummaryTotal {
    pub fn missing(total: u64) -> Self {
        Self {
            value: SummaryValue::Unknown,
            reported: 0,
            total,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageSummary {
    pub token_records: u64,
    pub input_tokens: SummaryTotal,
    pub output_tokens: SummaryTotal,
    pub cache_read_tokens: SummaryTotal,
    pub cache_write_tokens: SummaryTotal,
    pub total_tokens: SummaryTotal,
    pub credits_nanocredits: SummaryValue<u64>,
    pub cost_records: SummaryValue<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    Complete,
    Partial,
    Unknown,
    Withheld,
    NotApplicable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageReason {
    EarlierObservationsOmitted,
    CollectionLimitReached,
    PendingStatusUnknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceCoverage {
    pub state: CoverageState,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_observations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<ReadSnapshot>,
    #[serde(default)]
    pub reasons: Vec<CoverageReason>,
}

impl EvidenceCoverage {
    pub fn has_reason(&self, reason: CoverageReason) -> bool {
        self.reasons.contains(&reason)
    }
}

/// One provider-neutral work summary for an exact source/session scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSummary {
    #[serde(default = "default_contract_version")]
    pub contract_version: u16,
    pub scope: WorkSummaryScope,
    #[serde(default)]
    pub task: SummaryValue<WorkTask>,
    pub source_session: SourceSessionSummary,
    #[serde(default)]
    pub turn_worker: SummaryValue<TurnWorkerSummary>,
    #[serde(default)]
    pub latest_action: SummaryValue<ActionSummary>,
    #[serde(default)]
    pub pending_request: SummaryValue<PendingRequestSummary>,
    #[serde(default)]
    pub reported_changes: SummaryValue<ReportedChangesSummary>,
    #[serde(default)]
    pub verification: SummaryValue<VerificationSummary>,
    #[serde(default)]
    pub outcome: SummaryValue<OutcomeSummary>,
    #[serde(default)]
    pub usage: SummaryValue<UsageSummary>,
    #[serde(default)]
    pub evidence_refs: Vec<FactRef>,
    pub evidence_coverage: EvidenceCoverage,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_value_keeps_states_distinct() {
        assert_eq!(SummaryValue::<u64>::default(), SummaryValue::Unknown);
        let mut value = SummaryValue::Known(4_u64);
        assert_eq!(value.known(), Some(&4));
        value = value.map(|value| value + 1);
        assert_eq!(value, SummaryValue::Known(5));
        assert_eq!(
            SummaryValue::<u64>::Partial(5).map(|value| value + 1),
            SummaryValue::Partial(6)
        );
        assert_eq!(
            SummaryValue::<u64>::Absent.map(|value| value + 1),
            SummaryValue::Absent
        );
        assert_eq!(
            SummaryValue::<u64>::Withheld.map(|value| value + 1),
            SummaryValue::Withheld
        );
        assert_eq!(
            SummaryValue::<u64>::NotApplicable.map(|value| value + 1),
            SummaryValue::NotApplicable
        );
        assert!(!SummaryValue::Partial(1).is_known());
    }
}
