//! Typed file-evidence inventory for admitted observations and the legacy
//! archive surface.
//!
//! The inventory is intentionally narrow:
//! - structured metadata reports (`FileEdit` counts, `FileChange` target
//!   counts plus digest) are reported evidence, never verified disk writes;
//! - a generic file tool row without a paired typed edit fact has an unknown
//!   action and is never promoted to a write or to a read;
//! - legacy actions are classified only from explicit retained action names;
//! - checkout state and commit identity are distinct from file edits and never
//!   expand into a session-wide diff.
//!
//! Provider parsing stays inside registered harness adapters. This module
//! matches only provider-neutral observation kinds and legacy archive fields;
//! no provider name changes classification.

use agenturm_kernel::work_summary::FactRef;
use agenturm_kernel::{Observation, ObservationKind, ObservationScope, ReadSnapshot};
use agenturm_protocol::observation::ArtifactRevisionValue;
use serde_json::Value;
use std::collections::BTreeMap;

/// Evidence class required by the Changes surface field decisions.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum FileEvidenceClass {
    /// Metadata report about files or edits; not a verified disk mutation.
    Report,
    /// A recorded read/inspection operation; never an edit.
    Read,
    /// A write/edit attempt or checkout/workspace state; not a mergeable diff.
    WriteOrCheckout,
    /// A commit identity/record; never file paths or a file delta.
    Commit,
    /// Insufficient or unrecognised evidence; never promoted to another class.
    Unclassified,
}

impl FileEvidenceClass {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Report => "Reported file evidence",
            Self::Read => "Read only",
            Self::WriteOrCheckout => "Write or checkout",
            Self::Commit => "Commit",
            Self::Unclassified => "Unclassified file activity",
        }
    }
}

/// Fine-grained typed fact kind. Classification is derived from this kind and
/// never from a provider name.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum FileEvidenceKind {
    /// Adapter `FileEdit` count summary.
    ReportedEditCounts,
    /// Adapter `FileChange` target-count plus digest summary.
    ReportedTargets,
    /// Generic `Tool { category: "file" }` with no paired typed edit fact.
    GenericFileOperation,
    /// Legacy archive explicitly recorded a read/report-only action.
    RecordedRead,
    /// Legacy archive explicitly recorded a report/status action.
    RecordedReport,
    /// Legacy archive explicitly recorded a write/edit/patch/delete/rename.
    RecordedWrite,
    /// Legacy archive explicitly recorded a checkout/branch switch.
    RecordedCheckout,
    /// Legacy archive explicitly recorded a commit.
    RecordedCommit,
    /// Admitted opaque workspace revision observation.
    WorkspaceRevision,
    /// Admitted opaque `git_commit` artifact revision observation.
    CommitArtifact,
    /// An unrecognised legacy file action.
    UnclassifiedFileAction,
}

impl FileEvidenceKind {
    pub(crate) fn class(self) -> FileEvidenceClass {
        match self {
            Self::ReportedEditCounts | Self::ReportedTargets | Self::RecordedReport => {
                FileEvidenceClass::Report
            }
            Self::RecordedRead => FileEvidenceClass::Read,
            Self::RecordedWrite | Self::RecordedCheckout | Self::WorkspaceRevision => {
                FileEvidenceClass::WriteOrCheckout
            }
            Self::RecordedCommit | Self::CommitArtifact => FileEvidenceClass::Commit,
            Self::GenericFileOperation | Self::UnclassifiedFileAction => {
                FileEvidenceClass::Unclassified
            }
        }
    }
}

/// Action wording retained only when the source explicitly supplied it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RecordedFileAction {
    Report,
    Read,
    Write,
    Edit,
    Create,
    Delete,
    Patch,
    Rename,
    Move,
    Checkout,
    Commit,
    WorkspaceRevision,
    Unknown,
}

impl RecordedFileAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Report => "Report",
            Self::Read => "Read",
            Self::Write => "Write",
            Self::Edit => "Edit",
            Self::Create => "Create",
            Self::Delete => "Delete",
            Self::Patch => "Patch",
            Self::Rename => "Rename",
            Self::Move => "Move",
            Self::Checkout => "Checkout",
            Self::Commit => "Commit",
            Self::WorkspaceRevision => "Workspace revision",
            Self::Unknown => "Action not captured",
        }
    }
}

/// Recorded outcome. `SucceededReported` means the producer reported success;
/// it never means the present disk state was verified.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RecordedOutcome {
    Reported,
    Started,
    SucceededReported,
    FailedReported,
    Denied,
    Unknown,
}

impl RecordedOutcome {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Reported => "Reported",
            Self::Started => "Started",
            Self::SucceededReported => "Reported success",
            Self::FailedReported => "Reported failure",
            Self::Denied => "Denied",
            Self::Unknown => "Outcome unknown",
        }
    }
}

/// `FileEdit` counts preserve the adapter's reported units. They are file/
/// hunk counts, never proven line totals.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FileEditCounts {
    pub added: u16,
    pub updated: u16,
    pub deleted: u16,
    pub moved: u16,
}

impl FileEditCounts {
    pub(crate) fn total(self) -> u32 {
        u32::from(self.added)
            + u32::from(self.updated)
            + u32::from(self.deleted)
            + u32::from(self.moved)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RecordedPathRole {
    Recorded,
    From,
    To,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordedPath {
    pub role: RecordedPathRole,
    pub path: String,
}

impl RecordedPath {
    fn new(role: RecordedPathRole, path: &str) -> Option<Self> {
        valid_recorded_path(path).then(|| Self {
            role,
            path: path.to_owned(),
        })
    }
}

/// Legacy archive paths only. Adapter observations never carry paths here;
/// their paths and diff bodies stay behind the existing content grants.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordedPaths {
    pub entries: Vec<RecordedPath>,
    pub complete: bool,
}

impl RecordedPaths {
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.path.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RenamePair {
    pub from: String,
    pub to: String,
}

/// Exact retained identity for a legacy archive record. This mirrors the
/// legacy review reference fields without fabricating a native `FactRef`.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct LegacyFactRef {
    pub receiver_id: String,
    pub source_id: Option<String>,
    pub service: Option<String>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub event_id: Option<String>,
    pub time_unix_nano: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileFactIdentity {
    Observation(FactRef),
    LegacyArchive(LegacyFactRef),
}

impl FileFactIdentity {
    pub(crate) fn source_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => Some(fact.source_id.as_str()),
            Self::LegacyArchive(fact) => fact.source_id.as_deref(),
        }
    }

    pub(crate) fn session_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => fact.session_id.as_deref(),
            Self::LegacyArchive(fact) => fact.session_id.as_deref(),
        }
    }

    pub(crate) fn worker_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => fact.worker_id.as_deref(),
            Self::LegacyArchive(fact) => fact.agent_id.as_deref(),
        }
    }

    pub(crate) fn turn_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => fact.turn_id.as_deref(),
            Self::LegacyArchive(fact) => fact.turn_id.as_deref(),
        }
    }

    pub(crate) fn operation_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => fact.operation_id.as_deref(),
            Self::LegacyArchive(fact) => fact.event_id.as_deref(),
        }
    }

    pub(crate) fn event_id(&self) -> Option<&str> {
        match self {
            Self::Observation(fact) => Some(fact.event_id.as_str()),
            Self::LegacyArchive(fact) => fact.event_id.as_deref(),
        }
    }

    pub(crate) fn revision(&self) -> Option<u32> {
        match self {
            Self::Observation(fact) => Some(fact.revision),
            Self::LegacyArchive(_) => None,
        }
    }

    pub(crate) fn observed_at_unix_ns(&self) -> Option<u64> {
        match self {
            Self::Observation(fact) => fact.observed_at_unix_ns,
            Self::LegacyArchive(fact) => fact.time_unix_nano,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RelatedToolResult {
    pub fact: FactRef,
    pub outcome: RecordedOutcome,
}

/// One typed file-evidence fact with exact retained identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileEditFact {
    pub identity: FileFactIdentity,
    pub kind: FileEvidenceKind,
    pub action: RecordedFileAction,
    pub outcome: RecordedOutcome,
    pub counts: Option<FileEditCounts>,
    pub files: Option<u16>,
    pub digest: Option<String>,
    pub artifact_revision: Option<String>,
    pub paths: Option<RecordedPaths>,
    pub rename: Option<RenamePair>,
    pub related_tool_result: Option<RelatedToolResult>,
}

impl FileEditFact {
    pub(crate) fn class(&self) -> FileEvidenceClass {
        self.kind.class()
    }

    /// True only for facts that explicitly describe an edit/write report.
    /// Generic file operations and reads are deliberately excluded.
    pub(crate) fn is_edit_report(&self) -> bool {
        matches!(
            self.kind,
            FileEvidenceKind::ReportedEditCounts
                | FileEvidenceKind::ReportedTargets
                | FileEvidenceKind::RecordedWrite
        )
    }

    /// True only when the source recorded paths in an allowed surface.
    pub(crate) fn has_proven_paths(&self) -> bool {
        self.paths
            .as_ref()
            .is_some_and(|paths| !paths.entries.is_empty())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct EditFactInventory {
    /// Typed reports, artifact observations and legacy archive facts.
    pub facts: Vec<FileEditFact>,
    /// Generic file tool rows without a paired typed edit report. They are
    /// retained for audit but are never counted as writes or reads.
    pub unclassified_file_operations: Vec<FileEditFact>,
}

impl EditFactInventory {
    pub(crate) fn facts_of_class(
        &self,
        class: FileEvidenceClass,
    ) -> impl Iterator<Item = &FileEditFact> {
        self.facts.iter().filter(move |fact| fact.class() == class)
    }

    pub(crate) fn edit_reports(&self) -> impl Iterator<Item = &FileEditFact> {
        self.facts.iter().filter(|fact| fact.is_edit_report())
    }

    pub(crate) fn write_facts(&self) -> impl Iterator<Item = &FileEditFact> {
        self.facts
            .iter()
            .filter(|fact| fact.class() == FileEvidenceClass::WriteOrCheckout)
    }

    pub(crate) fn commit_facts(&self) -> impl Iterator<Item = &FileEditFact> {
        self.facts
            .iter()
            .filter(|fact| fact.class() == FileEvidenceClass::Commit)
    }
}

/// Input record for legacy archive inventory. Callers map their retained
/// legacy event fields into this narrow shape; provider parsing stays out of
/// shared code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LegacyFileRecord {
    pub receiver_id: String,
    pub source_id: Option<String>,
    pub service: Option<String>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub event_id: Option<String>,
    pub time_unix_nano: Option<u64>,
    pub action: String,
    pub result: Option<String>,
    pub paths: Vec<RecordedPath>,
    pub paths_complete: bool,
    pub rename_from: Option<String>,
    pub rename_to: Option<String>,
}

impl LegacyFileRecord {
    /// Parse the legacy receiver event shape used by the review/archive
    /// reader. Only explicit `domain = "file"` records are file evidence.
    /// Malformed or non-file records yield `None` rather than a guessed fact.
    pub(crate) fn from_event_json(value: &Value) -> Option<Self> {
        if value.get("domain").and_then(Value::as_str) != Some("file") {
            return None;
        }
        let receiver_id = value
            .get("receiver_id")
            .and_then(Value::as_str)
            .filter(|id| valid_identity_text(id))?
            .to_owned();
        let action = value
            .get("action")
            .and_then(Value::as_str)
            .filter(|action| !action.trim().is_empty())?
            .to_owned();
        let text = |field: &str| {
            value
                .get(field)
                .and_then(Value::as_str)
                .filter(|item| valid_identity_text(item))
                .map(str::to_owned)
        };
        let mut paths = Vec::new();
        if let Some(path) = value
            .get("subject")
            .and_then(Value::as_str)
            .and_then(|path| RecordedPath::new(RecordedPathRole::Recorded, path))
        {
            paths.push(path);
        }
        if let Some(rows) = value.get("paths").and_then(Value::as_array) {
            for row in rows {
                let Some(path) = row.get("path").and_then(Value::as_str) else {
                    continue;
                };
                let role = match row.get("role").and_then(Value::as_str) {
                    Some("from") => RecordedPathRole::From,
                    Some("to") => RecordedPathRole::To,
                    _ => RecordedPathRole::Recorded,
                };
                if let Some(entry) = RecordedPath::new(role, path)
                    && !paths.contains(&entry)
                {
                    paths.push(entry);
                }
            }
        }
        let from_field = ["from_path", "old_path"]
            .into_iter()
            .find_map(|field| value.get(field).and_then(Value::as_str));
        let to_field = ["to_path", "new_path"]
            .into_iter()
            .find_map(|field| value.get(field).and_then(Value::as_str));
        let rename_from = from_field
            .and_then(|path| RecordedPath::new(RecordedPathRole::From, path))
            .map(|path| {
                if !paths.contains(&path) {
                    paths.push(path.clone());
                }
                path.path
            });
        let rename_to = to_field
            .and_then(|path| RecordedPath::new(RecordedPathRole::To, path))
            .map(|path| {
                if !paths.contains(&path) {
                    paths.push(path.clone());
                }
                path.path
            });
        let event_id = value
            .get("id")
            .and_then(|id| match id {
                Value::String(id) if valid_identity_text(id) => Some(id.clone()),
                Value::Number(number) if number.is_i64() || number.is_u64() => {
                    Some(number.to_string())
                }
                _ => None,
            })
            .or_else(|| text("event_id"));
        let paths_complete = value
            .get("paths_complete")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        Some(Self {
            receiver_id,
            source_id: text("source_id"),
            service: text("service"),
            agent_id: text("agent_id"),
            session_id: text("session_id"),
            turn_id: text("turn_id"),
            event_id,
            time_unix_nano: value.get("time_unix_nano").and_then(Value::as_u64),
            action,
            result: text("result"),
            paths,
            paths_complete,
            rename_from,
            rename_to,
        })
    }
}

/// Inventory typed edit facts from admitted observations. Newest revision of
/// each source event wins, matching the rest of the retained-history readers.
pub(crate) fn inventory_observations(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
) -> EditFactInventory {
    let rows = latest_rows(evidence);
    let typed_operations: BTreeMap<ScopedOperationKey, Option<String>> = rows
        .iter()
        .filter(|row| {
            matches!(
                row.kind,
                ObservationKind::FileEdit(_) | ObservationKind::FileChange(_)
            )
        })
        .filter_map(|row| {
            let key = tool_result_key(row)?;
            let turn = row.identity.turn_id.clone().filter(|turn| !turn.is_empty());
            Some((key, turn))
        })
        .collect();
    let tool_results = tool_results_by_operation(&rows);

    let mut inventory = EditFactInventory::default();
    for row in rows {
        match &row.kind {
            ObservationKind::FileEdit(edit) => {
                inventory.facts.push(FileEditFact {
                    identity: FileFactIdentity::Observation(FactRef::from_observation(
                        row,
                        snapshot_id,
                    )),
                    kind: FileEvidenceKind::ReportedEditCounts,
                    action: action_for_counts(edit),
                    outcome: RecordedOutcome::Reported,
                    counts: Some(FileEditCounts {
                        added: edit.added,
                        updated: edit.updated,
                        deleted: edit.deleted,
                        moved: edit.moved,
                    }),
                    files: None,
                    digest: None,
                    artifact_revision: None,
                    paths: None,
                    rename: None,
                    related_tool_result: related_tool_result(row, snapshot_id, &tool_results),
                });
            }
            ObservationKind::FileChange(change) => {
                inventory.facts.push(FileEditFact {
                    identity: FileFactIdentity::Observation(FactRef::from_observation(
                        row,
                        snapshot_id,
                    )),
                    kind: FileEvidenceKind::ReportedTargets,
                    action: RecordedFileAction::Unknown,
                    outcome: RecordedOutcome::Reported,
                    counts: None,
                    files: Some(change.files),
                    digest: Some(change.digest.clone()),
                    artifact_revision: None,
                    paths: None,
                    rename: None,
                    related_tool_result: related_tool_result(row, snapshot_id, &tool_results),
                });
            }
            ObservationKind::Tool {
                category, result, ..
            } if category == "file" => {
                let paired = tool_result_key(row).is_some_and(|key| {
                    typed_operations.get(&key).is_some_and(|turn| {
                        turn.is_none()
                            || row.identity.turn_id.is_none()
                            || turn.as_deref() == row.identity.turn_id.as_deref()
                    })
                });
                if paired {
                    continue;
                }
                inventory.unclassified_file_operations.push(FileEditFact {
                    identity: FileFactIdentity::Observation(FactRef::from_observation(
                        row,
                        snapshot_id,
                    )),
                    kind: FileEvidenceKind::GenericFileOperation,
                    action: RecordedFileAction::Unknown,
                    outcome: tool_outcome(result),
                    counts: None,
                    files: None,
                    digest: None,
                    artifact_revision: None,
                    paths: None,
                    rename: None,
                    related_tool_result: None,
                });
            }
            ObservationKind::ArtifactRevision(artifact) => {
                let kind = match artifact.artifact_kind.as_str() {
                    "git_commit" => FileEvidenceKind::CommitArtifact,
                    "workspace" => FileEvidenceKind::WorkspaceRevision,
                    _ => continue,
                };
                let action = match kind {
                    FileEvidenceKind::CommitArtifact => RecordedFileAction::Commit,
                    _ => RecordedFileAction::WorkspaceRevision,
                };
                let revision = match &artifact.revision {
                    ArtifactRevisionValue::Known(token) => Some(token.clone()),
                    _ => None,
                };
                inventory.facts.push(FileEditFact {
                    identity: FileFactIdentity::Observation(FactRef::from_observation(
                        row,
                        snapshot_id,
                    )),
                    kind,
                    action,
                    outcome: RecordedOutcome::Reported,
                    counts: None,
                    files: None,
                    digest: None,
                    artifact_revision: revision,
                    paths: None,
                    rename: None,
                    related_tool_result: None,
                });
            }
            _ => {}
        }
    }
    inventory
}

/// Inventory legacy archive records using only explicit retained actions.
pub(crate) fn inventory_legacy_records(records: &[LegacyFileRecord]) -> EditFactInventory {
    let mut inventory = EditFactInventory::default();
    for record in records {
        inventory.facts.push(legacy_record_fact(record));
    }
    inventory
}

/// Inventory the already-projected edit list of one frozen legacy Review.
/// The projection's shape is consumed directly so no second parser can
/// disagree about which legacy actions are edits.
pub(crate) fn inventory_legacy_review_edits(review: &Value) -> EditFactInventory {
    let mut inventory = EditFactInventory::default();
    let Some(edits) = review.get("edits").and_then(Value::as_array) else {
        return inventory;
    };
    for edit in edits {
        if let Some(fact) = legacy_projected_edit_fact(edit) {
            inventory.facts.push(fact);
        }
    }
    inventory
}

fn latest_rows<'a>(evidence: &[&'a Observation]) -> Vec<&'a Observation> {
    let mut latest: BTreeMap<(&str, &str), &'a Observation> = BTreeMap::new();
    for &row in evidence {
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<&'a Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|row| {
        (
            row.observed_at_unix_ns,
            row.harness_id.as_str(),
            row.event_id.as_str(),
            row.revision,
        )
    });
    rows
}

type ObservationOperationKey = (String, String, Option<String>, Option<String>, String);
type ScopedOperationKey = (String, String, Option<String>, String);

fn observation_operation_key(row: &Observation) -> Option<ObservationOperationKey> {
    if row.identity.scope != ObservationScope::Session {
        return None;
    }
    Some((
        row.harness_id.as_str().to_owned(),
        row.identity.session_id.clone()?,
        row.identity.worker_id.clone(),
        row.identity.turn_id.clone(),
        row.identity.operation_id.clone()?,
    ))
}

fn typed_operation_key(row: &Observation) -> Option<ScopedOperationKey> {
    let (source, session, worker, turn, operation) = observation_operation_key(row)?;
    let turn = turn.filter(|turn| !turn.is_empty())?;
    let operation = (!operation.is_empty()).then_some(operation)?;
    Some((source, session, worker, format!("{turn}\u{1f}{operation}")))
}

fn tool_result_key(row: &Observation) -> Option<ScopedOperationKey> {
    let (source, session, worker, _turn, operation) = observation_operation_key(row)?;
    let operation = (!operation.is_empty()).then_some(operation)?;
    Some((source, session, worker, operation))
}

fn tool_results_by_operation<'a>(
    rows: &[&'a Observation],
) -> BTreeMap<ScopedOperationKey, Vec<&'a Observation>> {
    let mut results: BTreeMap<ScopedOperationKey, Vec<&'a Observation>> = BTreeMap::new();
    for &row in rows {
        let ObservationKind::Tool {
            category, result, ..
        } = &row.kind
        else {
            continue;
        };
        if result == "started" {
            continue;
        }
        if category == "file" {
            // A file tool completion is only a companion outcome for a typed
            // edit fact paired below; standalone file operations stay
            // unclassified.
        }
        if let Some(key) = tool_result_key(row) {
            results.entry(key).or_default().push(row);
        }
    }
    results
}

fn related_tool_result(
    row: &Observation,
    snapshot_id: Option<ReadSnapshot>,
    results: &BTreeMap<ScopedOperationKey, Vec<&Observation>>,
) -> Option<RelatedToolResult> {
    let (source, session, worker, turn, operation) = observation_operation_key(row)?;
    let turn = turn.filter(|turn| !turn.is_empty())?;
    let key = (source, session, worker, operation);
    let matching = results.get(&key)?.iter().filter_map(|candidate| {
        let ObservationKind::Tool { result, .. } = &candidate.kind else {
            return None;
        };
        let candidate_turn = candidate.identity.turn_id.as_deref();
        (candidate_turn.is_none() || candidate_turn == Some(turn.as_str())).then(|| {
            (
                candidate.observed_at_unix_ns,
                candidate.event_id.as_str(),
                candidate.revision,
                RelatedToolResult {
                    fact: FactRef::from_observation(candidate, snapshot_id),
                    outcome: tool_outcome(result),
                },
            )
        })
    });
    matching
        .max_by(|left, right| (left.0, left.1, left.2).cmp(&(right.0, right.1, right.2)))
        .map(|(_, _, _, related)| related)
}

fn tool_outcome(result: &str) -> RecordedOutcome {
    match result {
        "started" => RecordedOutcome::Started,
        "succeeded" => RecordedOutcome::SucceededReported,
        "failed" => RecordedOutcome::FailedReported,
        "denied" => RecordedOutcome::Denied,
        _ => RecordedOutcome::Unknown,
    }
}

fn action_for_counts(edit: &agenturm_kernel::FileEdit) -> RecordedFileAction {
    // Only name an action when the counts identify one unambiguous action.
    if edit.added > 0 && edit.updated == 0 && edit.deleted == 0 && edit.moved == 0 {
        RecordedFileAction::Create
    } else if edit.updated > 0 && edit.added == 0 && edit.deleted == 0 && edit.moved == 0 {
        RecordedFileAction::Edit
    } else if edit.deleted > 0 && edit.added == 0 && edit.updated == 0 && edit.moved == 0 {
        RecordedFileAction::Delete
    } else if edit.moved > 0 && edit.added == 0 && edit.updated == 0 && edit.deleted == 0 {
        RecordedFileAction::Move
    } else {
        RecordedFileAction::Unknown
    }
}

fn legacy_action(action: &str) -> (FileEvidenceKind, RecordedFileAction) {
    let normalized = action.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "write" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Write),
        "edit" | "update" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Edit),
        "add" | "create" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Create),
        "delete" | "remove" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Delete),
        "patch" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Patch),
        "rename" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Rename),
        "move" => (FileEvidenceKind::RecordedWrite, RecordedFileAction::Move),
        "read" | "inspect" | "open" => (FileEvidenceKind::RecordedRead, RecordedFileAction::Read),
        "report" | "status" | "summary" => {
            (FileEvidenceKind::RecordedReport, RecordedFileAction::Report)
        }
        "checkout" | "switch" => (
            FileEvidenceKind::RecordedCheckout,
            RecordedFileAction::Checkout,
        ),
        "commit" => (FileEvidenceKind::RecordedCommit, RecordedFileAction::Commit),
        _ => (
            FileEvidenceKind::UnclassifiedFileAction,
            RecordedFileAction::Unknown,
        ),
    }
}

fn legacy_outcome(result: Option<&str>) -> RecordedOutcome {
    match result
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "success" | "ok" | "completed" | "passed" => RecordedOutcome::SucceededReported,
        "failed" | "failure" | "error" => RecordedOutcome::FailedReported,
        "denied" => RecordedOutcome::Denied,
        _ => RecordedOutcome::Unknown,
    }
}

fn complete_rename(
    paths: &[RecordedPath],
    paths_complete: bool,
    from: Option<&str>,
    to: Option<&str>,
) -> Option<RenamePair> {
    if !paths_complete {
        return None;
    }
    let from_present: Vec<&str> = paths
        .iter()
        .filter(|path| path.role == RecordedPathRole::From)
        .map(|path| path.path.as_str())
        .collect();
    let to_present: Vec<&str> = paths
        .iter()
        .filter(|path| path.role == RecordedPathRole::To)
        .map(|path| path.path.as_str())
        .collect();
    let from = from.or_else(|| {
        (from_present.len() == 1 && from_present[0] != to_present.first().copied().unwrap_or(""))
            .then_some(from_present[0])
    });
    let to = to.or_else(|| (to_present.len() == 1).then_some(to_present[0]));
    let from = from?;
    let to = to?;
    (valid_recorded_path(from)
        && valid_recorded_path(to)
        && from != to
        && complete_roles_only(from_present.as_slice(), from)
        && complete_roles_only(to_present.as_slice(), to))
    .then(|| RenamePair {
        from: from.to_owned(),
        to: to.to_owned(),
    })
}

fn complete_roles_only(present: &[&str], expected: &str) -> bool {
    present.is_empty() || (present.len() == 1 && present[0] == expected)
}

fn legacy_record_fact(record: &LegacyFileRecord) -> FileEditFact {
    let (kind, action) = legacy_action(&record.action);
    let rename = matches!(
        action,
        RecordedFileAction::Rename | RecordedFileAction::Move
    )
    .then(|| {
        complete_rename(
            &record.paths,
            record.paths_complete,
            record.rename_from.as_deref(),
            record.rename_to.as_deref(),
        )
    })
    .flatten();
    let paths = (!record.paths.is_empty()).then(|| RecordedPaths {
        entries: record.paths.clone(),
        complete: record.paths_complete,
    });
    FileEditFact {
        identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
            receiver_id: record.receiver_id.clone(),
            source_id: record.source_id.clone(),
            service: record.service.clone(),
            agent_id: record.agent_id.clone(),
            session_id: record.session_id.clone(),
            turn_id: record.turn_id.clone(),
            event_id: record.event_id.clone(),
            time_unix_nano: record.time_unix_nano,
        }),
        kind,
        action,
        outcome: legacy_outcome(record.result.as_deref()),
        counts: None,
        files: None,
        digest: None,
        artifact_revision: None,
        paths,
        rename,
        related_tool_result: None,
    }
}

fn legacy_projected_edit_fact(edit: &Value) -> Option<FileEditFact> {
    let source = edit.get("source")?;
    let receiver_id = source
        .get("receiver_id")
        .and_then(Value::as_str)
        .filter(|id| valid_identity_text(id))?
        .to_owned();
    let text = |object: &Value, field: &str| {
        object
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| valid_identity_text(value))
            .map(str::to_owned)
    };
    let action_name = edit.get("action").and_then(Value::as_str)?;
    let (kind, action) = legacy_action(action_name);
    let mut paths = Vec::new();
    let mut paths_complete = edit
        .get("paths_complete")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(rows) = edit.get("paths").and_then(Value::as_array) {
        for row in rows {
            let Some(path) = row.get("path").and_then(Value::as_str) else {
                paths_complete = false;
                continue;
            };
            let role = match row.get("role").and_then(Value::as_str) {
                Some("from") => RecordedPathRole::From,
                Some("to") => RecordedPathRole::To,
                _ => RecordedPathRole::Recorded,
            };
            match RecordedPath::new(role, path) {
                Some(entry) => {
                    if !paths.contains(&entry) {
                        paths.push(entry);
                    }
                }
                None => paths_complete = false,
            }
        }
    } else if let Some(path) = edit
        .get("path")
        .and_then(Value::as_str)
        .and_then(|path| RecordedPath::new(RecordedPathRole::Recorded, path))
    {
        paths.push(path);
        paths_complete = true;
    }
    let rename_from = text(edit, "from_path");
    let rename_to = text(edit, "to_path");
    let rename = matches!(
        action,
        RecordedFileAction::Rename | RecordedFileAction::Move
    )
    .then(|| {
        complete_rename(
            &paths,
            paths_complete,
            rename_from.as_deref(),
            rename_to.as_deref(),
        )
    })
    .flatten();
    let event_id = source.get("id").and_then(|id| match id {
        Value::String(id) if valid_identity_text(id) => Some(id.clone()),
        Value::Number(number) if number.is_i64() || number.is_u64() => Some(number.to_string()),
        _ => None,
    });
    let paths = (!paths.is_empty()).then_some(RecordedPaths {
        entries: paths,
        complete: paths_complete,
    });
    let outcome = legacy_outcome(edit.get("result").and_then(Value::as_str));
    Some(FileEditFact {
        identity: FileFactIdentity::LegacyArchive(LegacyFactRef {
            receiver_id,
            source_id: text(source, "source_id"),
            service: text(source, "service"),
            agent_id: text(source, "agent_id"),
            session_id: text(source, "session_id"),
            turn_id: text(source, "turn_id"),
            event_id,
            time_unix_nano: source.get("time_unix_nano").and_then(Value::as_u64),
        }),
        kind,
        action,
        outcome,
        counts: None,
        files: None,
        digest: None,
        artifact_revision: None,
        paths,
        rename,
        related_tool_result: None,
    })
}

fn valid_identity_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_recorded_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4_096
        && !path.chars().any(|c| c.is_control() || c == '\u{7f}')
}

/// Support matrix documented for the Changes surface. Provider-specific
/// extraction stays in the owning adapter; this table records only what the
/// shared inventory can prove from already-admitted evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AdapterSupport {
    pub adapter: &'static str,
    pub report_facts: &'static str,
    pub read_facts: &'static str,
    pub write_checkout_facts: &'static str,
    pub commit_facts: &'static str,
    pub authorized_detail: &'static str,
}

pub(crate) const SUPPORT_MATRIX: &[AdapterSupport] = &[
    AdapterSupport {
        adapter: "Claude Code",
        report_facts: "file_edit counts for Write (added), Edit (updated), MultiEdit (one update per edit); never paths or lines",
        read_facts: "Read/Glob/Grep emit only a generic file tool row; the inventory keeps it unclassified and never infers a write",
        write_checkout_facts: "write/edit/multiedit tool_use is a reported edit attempt; outcome comes only from a paired exact tool_result when present; no checkout fact",
        commit_facts: "none (shell commands are not parsed into commit facts)",
        authorized_detail: "claude.edit_detail grant proves exact path and old/new edit text; no unified diff or line counts",
    },
    AdapterSupport {
        adapter: "Codex",
        report_facts: "FileChange item emits file_edit counts after explicit success; add/delete/update/move are file counts",
        read_facts: "read_file/read emit only a generic file tool row; never a write",
        write_checkout_facts: "successful FileChange is a reported edit; failed/denied FileChange emits no file_edit; no checkout fact",
        commit_facts: "git_commit artifact revisions are opaque commit identity; shell git commit text is not parsed here",
        authorized_detail: "codex.edit_detail grant proves path, action, optional unified diff/content; line delta only from diff",
    },
    AdapterSupport {
        adapter: "Pi",
        report_facts: "write/edit toolCall emits file_change (target count 1 + digest); no line or action counts",
        read_facts: "read emits only a generic file tool row; never file_change",
        write_checkout_facts: "file_change records the attempted write/edit call before result proof; outcome pairs with exact tool result when retained; no checkout fact",
        commit_facts: "none (bash shell checks/facts are not commit facts)",
        authorized_detail: "pi.edit_detail grant proves path and content or old/new text; no unified diff or line counts",
    },
    AdapterSupport {
        adapter: "OpenCode",
        report_facts: "native patch part emits file_change (file count + canonical record digest); no line counts",
        read_facts: "read tool emits only a generic file tool row; never a patch fact",
        write_checkout_facts: "patch part is a reported target list, not a verified write; no checkout fact",
        commit_facts: "none",
        authorized_detail: "opencode.edit_detail grant proves the bounded path list only; diffs unavailable",
    },
    AdapterSupport {
        adapter: "Kiro",
        report_facts: "none (edits capability is unsupported in the registered descriptor)",
        read_facts: "none",
        write_checkout_facts: "none",
        commit_facts: "none",
        authorized_detail: "no edit content grant kind",
    },
    AdapterSupport {
        adapter: "Legacy Python receiver archive",
        report_facts: "predicate report/status/summary actions classify as Report; projected review edits retain recorded paths and rename pairs",
        read_facts: "explicit read/inspect/open actions classify as Read and never as writes",
        write_checkout_facts: "write/edit/create/delete/patch/rename/move classify as recorded writes; checkout/switch is Checkout with no file delta",
        commit_facts: "explicit commit action classifies as Commit with no file paths; workspace artifact revisions never expand to file deltas",
        authorized_detail: "frozen review/archive evidence only; legacy detail is display-bounded and never re-read from the current working tree",
    },
];

#[cfg(test)]
mod tests;
