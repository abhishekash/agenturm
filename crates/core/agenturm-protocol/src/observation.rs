//! Shared `agenturm-observations/1` wire types for configured source adapters.
//!
//! An adapter converts native records into these values before sending a poll
//! reply. The host validates the schema, identities, payloads and poll budget
//! before committing observations with the cursor. The source ID in the batch
//! must echo the one assigned by the host.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::fmt;
use std::str::FromStr;

/// Observation encoding selected by the host's plugin catalog.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ObservationFormat {
    #[default]
    V1,
}

impl ObservationFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "agenturm-observations/1",
        }
    }
}

impl fmt::Display for ObservationFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnsupportedObservationFormat;

impl fmt::Display for UnsupportedObservationFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unsupported observation format")
    }
}

impl std::error::Error for UnsupportedObservationFormat {}

impl FromStr for ObservationFormat {
    type Err = UnsupportedObservationFormat;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == Self::V1.as_str() {
            Ok(Self::V1)
        } else {
            Err(UnsupportedObservationFormat)
        }
    }
}

pub const BACKFILL_SESSION_LIMIT: usize = 10;
pub const BACKFILL_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(48 * 60 * 60);

/// A finite source backfill, reported independently of the size of its page.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillState {
    #[default]
    Idle,
    Running,
    Paused,
    Failed,
    Cancelling,
    Cancelled,
    Completed,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillPhase {
    Sessions,
    Messages,
    Parts,
    Transcript,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackfillProgress {
    pub state: BackfillState,
    pub phase: Option<BackfillPhase>,
    pub selected_sessions: u8,
}

/// A version 1 poll response.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationBatch {
    #[serde(rename = "type")]
    kind: BatchType,
    protocol: u64,
    pub source_id: String,
    pub cursor: String,
    pub records: Vec<ObservationRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backfill: Option<BackfillProgress>,
}

impl ObservationBatch {
    pub fn new(
        source_id: impl Into<String>,
        cursor: impl Into<String>,
        records: Vec<ObservationRecord>,
    ) -> Self {
        Self {
            kind: BatchType::Batch,
            protocol: 1,
            source_id: source_id.into(),
            cursor: cursor.into(),
            records,
            backfill: None,
        }
    }

    pub fn protocol(&self) -> u64 {
        self.protocol
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BatchType {
    Batch,
}

/// One native event. `time_ns` is a canonical decimal Unix nanosecond timestamp.
/// `identity` is required for all facts other than source-scoped diagnostics.
#[derive(Debug, Serialize)]
pub struct ObservationRecord {
    pub event_id: String,
    pub revision: u32,
    pub time_ns: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<SessionIdentity>,
    #[serde(flatten)]
    pub fact: ObservationFact,
}

// Deserialize the record and its payload directly from JSON so duplicate keys
// cannot disappear into a generic map before field validation.
impl<'de> Deserialize<'de> for ObservationRecord {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Record {
            event_id: String,
            revision: u32,
            time_ns: String,
            identity: Option<SessionIdentity>,
            kind: FactKind,
            payload: Box<RawValue>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum FactKind {
            Usage,
            SpanTokenUsage,
            CreditUsage,
            ReportedCost,
            Tool,
            FileEdit,
            FileChange,
            McpCall,
            TraceSpan,
            InternalReview,
            NativeRequest,
            PermissionDecision,
            SessionDiscovered,
            Lifecycle,
            Check,
            ArtifactRevision,
            PullRequestRaised,
            Relationship,
            WorkerSpawn,
            WorkerLaunch,
            Message,
            Diagnostic,
        }

        let record = Record::deserialize(deserializer)?;
        let payload = record.payload.get();
        let fact = match record.kind {
            FactKind::Usage => serde_json::from_str(payload).map(ObservationFact::Usage),
            FactKind::SpanTokenUsage => {
                serde_json::from_str(payload).map(ObservationFact::SpanTokenUsage)
            }
            FactKind::CreditUsage => {
                serde_json::from_str(payload).map(ObservationFact::CreditUsage)
            }
            FactKind::ReportedCost => {
                serde_json::from_str(payload).map(ObservationFact::ReportedCost)
            }
            FactKind::Tool => serde_json::from_str(payload).map(ObservationFact::Tool),
            FactKind::FileEdit => serde_json::from_str(payload).map(ObservationFact::FileEdit),
            FactKind::FileChange => serde_json::from_str(payload).map(ObservationFact::FileChange),
            FactKind::McpCall => serde_json::from_str(payload).map(ObservationFact::McpCall),
            FactKind::TraceSpan => serde_json::from_str(payload).map(ObservationFact::TraceSpan),
            FactKind::InternalReview => {
                serde_json::from_str(payload).map(ObservationFact::InternalReview)
            }
            FactKind::NativeRequest => {
                serde_json::from_str(payload).map(ObservationFact::NativeRequest)
            }
            FactKind::PermissionDecision => {
                serde_json::from_str(payload).map(ObservationFact::PermissionDecision)
            }
            FactKind::SessionDiscovered => {
                if !payload.trim_start().starts_with('{') {
                    return Err(serde::de::Error::custom(
                        "invalid session discovery payload",
                    ));
                }
                serde_json::from_str(payload).map(ObservationFact::SessionDiscovered)
            }
            FactKind::Lifecycle => serde_json::from_str(payload).map(ObservationFact::Lifecycle),
            FactKind::Check => serde_json::from_str(payload).map(ObservationFact::Check),
            FactKind::ArtifactRevision => {
                serde_json::from_str(payload).map(ObservationFact::ArtifactRevision)
            }
            FactKind::PullRequestRaised => {
                serde_json::from_str(payload).map(ObservationFact::PullRequestRaised)
            }
            FactKind::Relationship => {
                serde_json::from_str(payload).map(ObservationFact::Relationship)
            }
            FactKind::WorkerSpawn => {
                if !payload.trim_start().starts_with('{') {
                    return Err(serde::de::Error::custom("invalid worker spawn payload"));
                }
                serde_json::from_str(payload).map(ObservationFact::WorkerSpawn)
            }
            FactKind::WorkerLaunch => {
                if !payload.trim_start().starts_with('{') {
                    return Err(serde::de::Error::custom("invalid worker launch payload"));
                }
                serde_json::from_str(payload).map(ObservationFact::WorkerLaunch)
            }
            FactKind::Message => serde_json::from_str(payload).map(ObservationFact::Message),
            FactKind::Diagnostic => serde_json::from_str(payload).map(ObservationFact::Diagnostic),
        }
        .map_err(|_| serde::de::Error::custom("invalid observation payload"))?;
        Ok(Self {
            event_id: record.event_id,
            revision: record.revision,
            time_ns: record.time_ns,
            identity: record.identity,
            fact,
        })
    }
}

/// Native session and optional worker, turn and operation identifiers.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionIdentity {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl SessionIdentity {
    pub fn session(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            worker_id: None,
            turn_id: None,
            operation_id: None,
        }
    }
}

/// Source-neutral observation payload. The host validates each payload's values.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ObservationFact {
    Usage(Usage),
    SpanTokenUsage(SpanTokenUsage),
    CreditUsage(CreditUsage),
    ReportedCost(ReportedCost),
    Tool(Tool),
    FileEdit(FileEdit),
    FileChange(FileChange),
    McpCall(McpCall),
    TraceSpan(TraceSpan),
    InternalReview(crate::native_review::InternalReview),
    NativeRequest(crate::native_review::NativeRequest),
    PermissionDecision(crate::permission::PermissionDecision),
    SessionDiscovered(SessionDiscovered),
    Lifecycle(Lifecycle),
    Check(Check),
    ArtifactRevision(ArtifactRevisionObservation),
    PullRequestRaised(PullRequestRaised),
    Relationship(Relationship),
    WorkerSpawn(WorkerSpawn),
    WorkerLaunch(WorkerLaunch),
    Message(Message),
    Diagnostic(Diagnostic),
}

/// Bounded artifact/revision observation metadata. It carries an opaque
/// artifact kind and revision token plus provenance only: no filesystem paths,
/// working directories, commands, diffs, prompts or content bodies.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRevisionObservation {
    pub artifact_kind: String,
    #[serde(default)]
    pub revision: ArtifactRevisionValue,
    #[serde(default)]
    pub origin: ArtifactRevisionOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_fact: Option<ArtifactRevisionLink>,
}

/// Retention state of an opaque artifact revision token. Missing, partial,
/// withheld and absent values stay explicit and never become exact.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "state",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ArtifactRevisionValue {
    Known(String),
    Absent,
    #[default]
    Unknown,
    Withheld,
    Partial(String),
    NotApplicable,
}

impl ArtifactRevisionValue {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Known(token) | Self::Partial(token) => {
                valid_artifact_token(token, MAX_ARTIFACT_REVISION_BYTES)
            }
            Self::Absent | Self::Unknown | Self::Withheld | Self::NotApplicable => true,
        }
    }

    pub fn known_token(&self) -> Option<&str> {
        match self {
            Self::Known(token) => Some(token),
            _ => None,
        }
    }
}

/// How an artifact revision observation was obtained.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRevisionOrigin {
    /// Explicitly reported by the producer for this exact fact.
    ProducerDeclared,
    /// Captured from an explicitly selected, authorized workspace observation.
    AuthorizedWorkspaceCapture,
    /// The origin is not retained for this observation.
    #[default]
    Unknown,
    /// The origin exists but is withheld at this boundary.
    Withheld,
}

impl ArtifactRevisionOrigin {
    pub fn is_recorded(self) -> bool {
        matches!(
            self,
            Self::ProducerDeclared | Self::AuthorizedWorkspaceCapture
        )
    }
}

/// Explicit producer link from an artifact revision observation to one exact
/// admitted fact in the same source/session/worker/turn scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRevisionLink {
    pub event_id: String,
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl ArtifactRevisionLink {
    pub fn is_valid(&self) -> bool {
        valid_artifact_event_id(&self.event_id)
            && self.revision <= i32::MAX as u32
            && self
                .operation_id
                .as_deref()
                .is_none_or(|value| valid_artifact_identity_part(value, 512))
    }
}

pub const MAX_ARTIFACT_KIND_BYTES: usize = 64;
pub const MAX_ARTIFACT_REVISION_BYTES: usize = 256;

impl ArtifactRevisionObservation {
    pub fn is_valid(&self) -> bool {
        valid_artifact_token(&self.artifact_kind, MAX_ARTIFACT_KIND_BYTES)
            && self.revision.is_valid()
            && self
                .linked_fact
                .as_ref()
                .is_none_or(ArtifactRevisionLink::is_valid)
    }
}

fn valid_artifact_token(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .as_bytes()
            .last()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        && !value.contains("..")
}

fn valid_artifact_event_id(value: &str) -> bool {
    valid_artifact_identity_part(value, 256)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

fn valid_artifact_identity_part(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

/// A validated native header established an identity, without execution state.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionDiscovered {}

/// Explicit evidence of a child worker spawned within the parent session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerSpawn {
    pub child_worker_id: String,
}

impl WorkerSpawn {
    pub fn is_valid_for(&self, parent_worker_id: Option<&str>) -> bool {
        is_valid_child_worker_id(&self.child_worker_id, parent_worker_id)
    }
}

/// Explicit evidence of a child worker asynchronously launched within the
/// parent session. A launch claims only the child identity and the launched
/// state; it never claims a resolution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLaunch {
    pub child_worker_id: String,
}

impl WorkerLaunch {
    pub fn is_valid_for(&self, parent_worker_id: Option<&str>) -> bool {
        is_valid_child_worker_id(&self.child_worker_id, parent_worker_id)
    }
}

fn is_valid_child_worker_id(child_worker_id: &str, parent_worker_id: Option<&str>) -> bool {
    let id = child_worker_id.as_bytes();
    !id.is_empty()
        && id.len() <= 200
        && id[0].is_ascii_alphanumeric()
        && id
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(byte))
        && parent_worker_id != Some(child_worker_id)
}

/// Counts from one explicitly successful file edit. Native paths and diffs
/// stay in the source transcript and are outside this observation contract.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileEdit {
    pub added: u16,
    pub updated: u16,
    pub deleted: u16,
    pub moved: u16,
}

impl FileEdit {
    pub const MAX_CHANGES: usize = 256;

    pub fn is_valid(self) -> bool {
        let total = self.added as usize
            + self.updated as usize
            + self.deleted as usize
            + self.moved as usize;
        (1..=Self::MAX_CHANGES).contains(&total)
    }
}

/// Bounded file-change summary for a native patch record that lists edited
/// paths without per-file add/delete counts. A SHA-256 commitment to the
/// canonical native patch record binds the private path list; paths and diff
/// bodies stay in the source and are disclosed only through a content grant.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileChange {
    /// Number of distinct files named by the patch, at least one.
    pub files: u16,
    /// SHA-256 of the canonical native patch record, not its opaque Git hash.
    pub digest: String,
}

impl FileChange {
    pub const MAX_FILES: usize = FileEdit::MAX_CHANGES;

    pub fn is_valid(&self) -> bool {
        (1..=Self::MAX_FILES).contains(&usize::from(self.files))
            && self.digest.len() == 64
            && self
                .digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

/// Recognizes the native producer's opaque 40-character lowercase hex hash.
pub fn is_patch_digest(digest: &str) -> bool {
    digest.len() == 40
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Derives the bounded change summary for one native OpenCode patch part.
/// Adapters emit the resulting `file_change` fact, and the private detail
/// reveal re-recognizes the exact same shape before any disclosure. The
/// native part carries only an edited-path list and a producer digest, so no
/// per-file add/delete counts exist and none are invented; the paths stay in
/// the source database and only the count and digest cross the adapter.
///
/// A patch with no files, more than `FileChange::MAX_FILES` files, a
/// non-string entry, or a digest that is not 40 lowercase hex is malformed
/// and yields `None`.
pub fn opencode_patch_change(part: &serde_json::Value) -> Option<FileChange> {
    use sha2::{Digest, Sha256};
    if part.get("type").and_then(serde_json::Value::as_str) != Some("patch") {
        return None;
    }
    let files = part.get("files")?.as_array()?;
    if !(1..=FileChange::MAX_FILES).contains(&files.len()) {
        return None;
    }
    if !files
        .iter()
        .all(|file| file.as_str().is_some_and(|path| !path.is_empty()))
    {
        return None;
    }
    let distinct: std::collections::BTreeSet<_> =
        files.iter().filter_map(serde_json::Value::as_str).collect();
    if distinct.len() != files.len() {
        return None;
    }
    let digest = part.get("hash")?.as_str()?;
    if !is_patch_digest(digest) {
        return None;
    }
    Some(FileChange {
        files: u16::try_from(files.len()).ok()?,
        // The producer's hash may describe a Git snapshot, not the path list.
        // Bind every native field ourselves so a same-count path rewrite with
        // the same producer hash cannot authorize disclosure of new content.
        digest: format!("{:x}", Sha256::digest(serde_json::to_vec(part).ok()?)),
    })
}

/// Derives a content-free Pi file-change summary for one exact native tool
/// call. Pi's `write` and `edit` calls name one target path but do not prove
/// whether `write` created or replaced a file, so this reports only the
/// affected-file count and a commitment to the native call arguments.
pub fn pi_file_change(name: &str, input: Option<&serde_json::Value>) -> Option<FileChange> {
    use sha2::{Digest, Sha256};
    let fields = input?.as_object()?;
    let tool = name.to_ascii_lowercase();
    if !matches!(tool.as_str(), "write" | "edit") {
        return None;
    }
    let path = fields.get("path")?.as_str()?;
    if path.is_empty() || path.len() > 512 || path.chars().any(char::is_control) {
        return None;
    }
    match tool.as_str() {
        "write"
            if fields
                .get("content")
                .and_then(serde_json::Value::as_str)
                .is_some() => {}
        "edit"
            if fields
                .get("oldText")
                .and_then(serde_json::Value::as_str)
                .is_some()
                && fields
                    .get("newText")
                    .and_then(serde_json::Value::as_str)
                    .is_some() => {}
        _ => return None,
    }
    let digest = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&serde_json::json!({
                "tool": name,
                "arguments": input?,
            }))
            .ok()?
        )
    );
    Some(FileChange { files: 1, digest })
}

/// Derives the edit-count summary for one recognized Claude Code file-edit
/// tool_use block. Adapters emit the resulting `file_edit` fact, and private
/// detail reveal re-recognizes the exact same shape before any disclosure.
/// The input carries file paths and content, which stay in the source
/// transcript: only the counts below ever leave an adapter.
///
/// Recognized tools (case-insensitive) and their deterministic derivations:
/// - `Write` counts one added file. The native input carries only `file_path`
///   and `content` with no overwrite evidence, so an update can never be
///   distinguished from a creation and `added` is the honest mapping.
/// - `Edit` counts one updated file.
/// - `MultiEdit` counts one update per edit in its `edits` array; an empty
///   array or one larger than `FileEdit::MAX_CHANGES` is not summarized.
///
/// A missing, non-object, or file-less input is malformed and yields `None`.
pub fn claude_file_edit_summary(name: &str, input: Option<&serde_json::Value>) -> Option<FileEdit> {
    let fields = input?.as_object()?;
    if !fields
        .get("file_path")
        .is_some_and(|path| path.as_str().is_some_and(|path| !path.is_empty()))
    {
        return None;
    }
    match name.to_ascii_lowercase().as_str() {
        "write" => Some(FileEdit {
            added: 1,
            ..FileEdit::default()
        }),
        "edit" => Some(FileEdit {
            updated: 1,
            ..FileEdit::default()
        }),
        "multiedit" => {
            let edits = fields.get("edits")?.as_array()?;
            if !(1..=FileEdit::MAX_CHANGES).contains(&edits.len()) {
                return None;
            }
            Some(FileEdit {
                updated: u16::try_from(edits.len()).ok()?,
                ..FileEdit::default()
            })
        }
        _ => None,
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

/// Counters reported on an exact producer span. Breakdown fields are
/// recorded independently of the producer's input and output totals.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpanTokenUsage {
    pub span: TraceSpanIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

impl SpanTokenUsage {
    pub fn is_valid(&self) -> bool {
        let counters = [
            self.input_tokens,
            self.output_tokens,
            self.cache_read_input_tokens,
            self.cache_write_input_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ];
        self.span.is_valid()
            && counters.iter().any(Option::is_some)
            && counters
                .into_iter()
                .flatten()
                .all(|count| count <= i64::MAX as u64)
    }

    pub fn matches_event(&self, event_id: &str) -> bool {
        self.span.matches_event("otlp-usage:", event_id)
    }
}

/// Native provider credit usage at a fixed precision of nine decimal places.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreditUsage {
    pub nanocredits: u64,
}

pub const NANOCREDITS_PER_CREDIT: u64 = 1_000_000_000;
pub const NANOUNITS_PER_CURRENCY_UNIT: u64 = 1_000_000_000;

/// A monetary amount supplied by a producer, with its original currency.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedCost {
    pub currency: String,
    pub nanounits: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<TraceSpanIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_origin: Option<NativeCostOrigin>,
}

/// Provenance of an amount taken from a retained native assistant record.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCostOrigin {
    pub basis: NativeCostBasis,
    pub rounded: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeCostBasis {
    Estimate,
    ProviderReported,
    Unknown,
}

/// The producer's immutable OTLP trace and span IDs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TraceSpanIdentity {
    pub trace_id: String,
    pub span_id: String,
}

impl TraceSpanIdentity {
    pub fn is_valid(&self) -> bool {
        valid_otlp_id(&self.trace_id, 16) && valid_otlp_id(&self.span_id, 8)
    }

    pub fn matches_event(&self, prefix: &str, event_id: &str) -> bool {
        event_id
            .strip_prefix(prefix)
            .and_then(|ids| ids.split_once(':'))
            == Some((self.trace_id.as_str(), self.span_id.as_str()))
    }
}

impl ReportedCost {
    /// Native harnesses store JSON number amounts calculated or obtained by the
    /// producer. Round the recorded decimal to the nearest nano-unit.
    pub fn native_amount(
        currency: &str,
        basis: NativeCostBasis,
        value: &serde_json::value::RawValue,
    ) -> Option<Self> {
        let (nanounits, rounded) = parse_currency_amount(value.get(), true)?;
        let cost = Self {
            currency: currency.into(),
            nanounits,
            span: None,
            native_origin: Some(NativeCostOrigin { basis, rounded }),
        };
        cost.is_valid().then_some(cost)
    }

    pub fn is_valid(&self) -> bool {
        self.currency.len() == 3
            && self.currency.bytes().all(|byte| byte.is_ascii_uppercase())
            && self.nanounits <= i64::MAX as u64
            && self.span.as_ref().is_none_or(TraceSpanIdentity::is_valid)
            && self
                .native_origin
                .is_none_or(|origin| self.span.is_none() && (!origin.rounded || self.nanounits > 0))
    }

    pub fn matches_event(&self, event_id: &str) -> bool {
        self.span
            .as_ref()
            .is_none_or(|span| span.matches_event("otlp-cost:", event_id))
    }

    pub fn matches_evidence(&self, event_id: &str, operation_id: Option<&str>) -> bool {
        self.matches_event(event_id)
            && (self.native_origin.is_none()
                || operation_id
                    .is_some_and(|message| event_id.strip_suffix(":cost") == Some(message)))
    }
}

/// Parses an exactly representable nonnegative decimal currency amount.
pub fn parse_currency_nanounits(value: &str) -> Option<u64> {
    parse_currency_amount(value, false).map(|(nanounits, _)| nanounits)
}

fn parse_currency_amount(value: &str, allow_rounding: bool) -> Option<(u64, bool)> {
    if value.is_empty() || value.len() > 48 {
        return None;
    }
    let (mantissa, exponent) = match value.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (value, 0),
    };
    if !(-64..=64).contains(&exponent) {
        return None;
    }
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_end_matches('0').trim_start_matches('0');
    if significant.is_empty() {
        return Some((0, false));
    }
    let trailing = digits.len() - digits.trim_end_matches('0').len();
    let integer_scale = (NANOUNITS_PER_CURRENCY_UNIT.ilog10() as i32)
        .checked_add(exponent)?
        .checked_add(trailing as i32)?
        .checked_sub(fraction.len() as i32)?;
    if let Ok(exponent) = u32::try_from(integer_scale) {
        let scale = 10u64.checked_pow(exponent)?;
        let result = significant.parse::<u64>().ok()?.checked_mul(scale)?;
        return (result <= i64::MAX as u64).then_some((result, false));
    }
    if !allow_rounding {
        return None;
    }
    let integer_digits = significant.len().checked_sub((-integer_scale) as usize)?;
    let (integer, fraction) = significant.split_at(integer_digits);
    let whole = if integer.is_empty() {
        0
    } else {
        integer.parse::<u64>().ok()?
    };
    if whole >= i64::MAX as u64 {
        return None;
    }
    let rounded = whole + u64::from(fraction.as_bytes()[0] >= b'5');
    (rounded > 0).then_some((rounded, true))
}

#[cfg(test)]
mod reported_cost_tests {
    use super::*;

    #[test]
    fn native_amount_distinguishes_explicit_zero_from_missing_precision() {
        for (literal, expected) in [
            ("0.0", Some((0, false))),
            ("0.00123", Some((1_230_000, false))),
            ("0.001230000000000001", Some((1_230_000, true))),
            ("0.0000000005", Some((1, true))),
            ("0.00000000049999999999999999", None),
            ("0.0000000001", None),
            ("9223372036.8547758069", Some((i64::MAX as u64, true))),
            ("9223372036.8547758071", None),
            ("1e-400", None),
            ("1e400", None),
            ("-0.00123", None),
            ("null", None),
            (r#""0""#, None),
            (r#"{"amount":0}"#, None),
        ] {
            let raw = serde_json::from_str(literal).unwrap();
            let output = ReportedCost::native_amount("USD", NativeCostBasis::Estimate, raw)
                .map(|cost| (cost.nanounits, cost.native_origin.unwrap().rounded));
            assert_eq!(output, expected, "{literal}");
        }
    }

    #[test]
    fn existing_span_cost_keeps_its_exact_serialized_shape() {
        let previous = concat!(
            r#"{"currency":"USD","nanounits":0,"span":{"trace_id":"11111111111111111111111111111111","#,
            r#""span_id":"2222222222222222"}}"#,
        );
        let cost: ReportedCost = serde_json::from_str(previous).unwrap();
        assert!(cost.native_origin.is_none());
        assert_eq!(serde_json::to_string(&cost).unwrap(), previous);
    }
}

pub const MAX_TOOL_OPERATION_BYTES: usize = 64;

/// A bounded, non-private operation name such as `pytest`, `cargo test`, or
/// `edit`. Raw prompts, commands, arguments, paths, and output never fit.
pub fn is_valid_tool_operation(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOOL_OPERATION_BYTES
        && value
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && !value.contains("..")
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b" ._-".contains(&byte)
        })
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// `shell`, `file`, `mcp`, or `other`.
    pub category: String,
    /// `started`, `succeeded`, `failed`, or `denied`.
    pub result: String,
    /// Bounded safe operation name; old histories omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

/// Privacy-bounded details of a native MCP call, linked by the record's
/// session and operation identity.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub method: McpMethod,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ns: Option<u64>,
    pub result: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum McpMethod {
    #[serde(rename = "tools/call")]
    ToolsCall,
}

impl McpMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolsCall => "tools/call",
        }
    }
}

/// MCP labels are identifiers, so paths, arguments, and free text cannot
/// cross the metadata boundary through these fields.
pub fn is_mcp_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Splits the exact native qualified tool name, rejecting ambiguous separators
/// and labels that cannot cross the metadata boundary.
pub fn mcp_tool_labels(name: &str) -> Option<(&str, &str)> {
    let (server, tool) = name.strip_prefix("mcp__")?.split_once("__")?;
    (!tool.contains("__") && is_mcp_identifier(server) && is_mcp_identifier(tool))
        .then_some((server, tool))
}

pub fn is_valid_mcp_metadata(
    server: Option<&str>,
    tool: Option<&str>,
    duration_ns: Option<u64>,
    result: &str,
) -> bool {
    (server.is_some() || tool.is_some() || duration_ns.is_some())
        && server.is_none_or(is_mcp_identifier)
        && tool.is_none_or(is_mcp_identifier)
        && duration_ns.is_none_or(|duration| duration <= i64::MAX as u64)
        && matches!(result, "started" | "succeeded" | "failed" | "denied")
}

/// Structural OTLP trace evidence. The observation time is the native span
/// end time. Span names, attributes, events, and links are outside this DTO.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TraceSpan {
    pub trace_id: String,
    pub span_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    /// Explicit harness source for the observation's native session identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_source_id: Option<String>,
    /// Explicit native operation anchor; never inferred from a span name or time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_operation_id: Option<String>,
    pub started_at_unix_ns: u64,
    pub status: TraceStatus,
}

impl TraceSpan {
    pub fn is_valid(&self, ended_at_unix_ns: u64) -> bool {
        valid_otlp_id(&self.trace_id, 16)
            && valid_otlp_id(&self.span_id, 8)
            && self
                .parent_span_id
                .as_deref()
                .is_none_or(|parent| valid_otlp_id(parent, 8) && parent != self.span_id)
            && self.target_operation_id.as_deref().is_none_or(|operation| {
                self.target_source_id.is_some()
                    && !operation.is_empty()
                    && operation.len() <= 200
                    && operation
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
            })
            && (1..=ended_at_unix_ns).contains(&self.started_at_unix_ns)
            && ended_at_unix_ns <= i64::MAX as u64
    }
}

/// Progress reported by a producer independently of the trace's span exports.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TraceProgress {
    pub trace_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_source_id: Option<String>,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent_basis_points: Option<u16>,
}

impl TraceProgress {
    pub const EVENT_PREFIX: &str = "otlp-progress:";

    pub fn is_valid(&self, event_id: &str, observed_at_unix_ns: u64) -> bool {
        event_id
            .strip_prefix(Self::EVENT_PREFIX)
            .is_some_and(|id| valid_otlp_id(id, 16))
            && valid_otlp_id(&self.trace_id, 16)
            && (1..=i64::MAX as u64).contains(&observed_at_unix_ns)
            && self
                .percent_basis_points
                .is_none_or(|percent| percent <= 10_000)
            && valid_progress_stage(&self.stage)
    }
}

fn valid_progress_stage(stage: &str) -> bool {
    const CREDENTIAL_PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "akia",
        "aiza",
        "xoxb-",
        "xoxa-",
        "xoxp-",
        "xoxr-",
        "xoxs-",
        "bearer-",
        "bearer_",
        "authorization-",
        "authorization_",
        "password-",
        "password_",
        "api_key-",
        "api_key_",
        "secret-",
        "secret_",
    ];
    if stage.is_empty()
        || stage.len() > 64
        || !stage.as_bytes()[0].is_ascii_alphabetic()
        || !stage
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        || (stage.len() >= 32 && stage.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return false;
    }
    let lower = stage.to_ascii_lowercase();
    std::iter::once(lower.as_str())
        .chain(
            lower
                .match_indices(['.', '_', '-'])
                .map(|(index, _)| &lower[index + 1..]),
        )
        .all(|segment| {
            !CREDENTIAL_PREFIXES
                .iter()
                .any(|prefix| segment.starts_with(prefix))
        })
}

pub(crate) fn valid_otlp_id(value: &str, bytes: usize) -> bool {
    value.len() == bytes * 2
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceStatus {
    Unset,
    Ok,
    Error,
}

impl TraceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unset => "unset",
            Self::Ok => "ok",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lifecycle {
    /// `running`, `completed`, `interrupted`, `failed`, or `paused`.
    pub state: String,
    /// Optional bounded code. Omit the raw message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// `test`, `lint`, or `build`.
    pub category: String,
    /// `passed`, `failed`, or `unknown`.
    pub result: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestRaised {
    /// GitHub owner and repository, separated by one slash.
    pub repository: String,
    /// GitHub pull request number.
    pub number: u64,
}

/// An explicit parent relationship for the session named in the record's identity.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub relationship_kind: RelationshipKind,
    pub parent_session_id: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationshipKind {
    Delegated,
    Forked,
}

impl RelationshipKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delegated => "delegated",
            Self::Forked => "forked",
        }
    }
}

/// Validates the bounded GitHub reference retained as work-result evidence.
pub fn is_github_pull_request(repository: &str, number: u64) -> bool {
    let Some((owner, name)) = repository.split_once('/') else {
        return false;
    };
    (1..=i64::MAX as u64).contains(&number)
        && (1..=39).contains(&owner.len())
        && owner.as_bytes()[0].is_ascii_alphanumeric()
        && owner.as_bytes()[owner.len() - 1].is_ascii_alphanumeric()
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && (1..=100).contains(&name.len())
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    /// `user` or `assistant`.
    pub role: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    /// Bounded code. The host retains only codes from its closed catalog.
    pub code: String,
    /// `info`, `warning`, or `error`.
    pub severity: String,
}

#[cfg(test)]
mod artifact_revision_tests {
    use super::*;
    use serde_json::json;

    fn record_payload() -> serde_json::Value {
        json!({
            "artifact_kind": "workspace",
            "revision": {
                "state": "known",
                "value": format!("sha256:{}", "a".repeat(64))
            },
            "origin": "producer_declared",
            "linked_fact": {
                "event_id": "check-pass-a",
                "revision": 0
            }
        })
    }

    #[test]
    fn artifact_revision_wire_payload_roundtrips_without_private_fields() {
        let batch = json!({
            "type": "batch",
            "protocol": 1,
            "source_id": "harness.fixture.artifact",
            "cursor": "cursor",
            "records": [{
                "event_id": "artifact-rev-a",
                "revision": 0,
                "kind": "artifact_revision",
                "time_ns": "100",
                "identity": {"session_id": "session", "worker_id": "worker"},
                "payload": record_payload()
            }]
        });
        let decoded: ObservationBatch = serde_json::from_value(batch.clone()).unwrap();
        assert_eq!(decoded.records.len(), 1);
        let ObservationFact::ArtifactRevision(artifact) = &decoded.records[0].fact else {
            panic!("expected artifact revision fact");
        };
        assert!(artifact.is_valid());
        assert_eq!(artifact.origin, ArtifactRevisionOrigin::ProducerDeclared);
        let expected = format!("sha256:{}", "a".repeat(64));
        assert_eq!(artifact.revision.known_token(), Some(expected.as_str()));

        let encoded = serde_json::to_value(&decoded).unwrap();
        let roundtrip: ObservationBatch = serde_json::from_value(encoded).unwrap();
        assert!(matches!(
            roundtrip.records[0].fact,
            ObservationFact::ArtifactRevision(_)
        ));
    }

    #[test]
    fn tool_operation_is_additive_and_bounded() {
        let old: Tool =
            serde_json::from_str(r#"{"category":"shell","result":"succeeded"}"#).unwrap();
        assert_eq!(old.operation, None);
        let enriched: Tool = serde_json::from_str(
            r#"{"category":"shell","result":"succeeded","operation":"cargo test"}"#,
        )
        .unwrap();
        assert_eq!(enriched.operation.as_deref(), Some("cargo test"));
        assert_eq!(
            serde_json::to_string(&old).unwrap(),
            r#"{"category":"shell","result":"succeeded"}"#
        );
        for valid in [
            "pytest",
            "cargo test",
            "cargo build",
            "cargo clippy",
            "go test",
            "go build",
            "ruff check",
            "python -m pytest",
            "python3 -m unittest",
            "read",
            "write",
            "edit",
            "patch",
            "a.b_c-d",
        ] {
            assert!(is_valid_tool_operation(valid), "{valid}");
        }
        let longest = "a".repeat(MAX_TOOL_OPERATION_BYTES);
        let too_long = "a".repeat(MAX_TOOL_OPERATION_BYTES + 1);
        assert!(is_valid_tool_operation(&longest));
        for invalid in [
            "",
            "Pytest",
            "/private",
            "../private",
            "..",
            "a\nb",
            "a,b",
            " two",
            "a..b",
            too_long.as_str(),
        ] {
            assert!(!is_valid_tool_operation(invalid), "{invalid}");
        }
    }

    #[test]
    fn artifact_revision_wire_payload_rejects_paths_unknown_fields_and_bad_states() {
        let base = record_payload();
        let mut invalid_payloads = vec![
            json!({"artifact_kind": "../private", "revision": {"state": "unknown"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "known", "value": "/tmp/private"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "known", "value": "two..dots"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "partial"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown", "value": "sha256:a"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown"}, "origin": "inferred"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown"}, "origin": "unknown", "path": "PRIVATE_PATH_SENTINEL"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown"}, "origin": "unknown", "linked_fact": {"event_id": "../private", "revision": 0}}),
        ];
        let mut nested = base.clone();
        nested["revision"]["raw_payload"] = json!("PRIVATE_PAYLOAD_SENTINEL");
        invalid_payloads.push(nested);
        // Wire deserialization may retain raw strings for the host validation
        // boundary, but rejected values must never be accepted as valid
        // bounded metadata and unknown fields must fail closed.
        for payload in invalid_payloads {
            let record = json!({
                "type": "batch",
                "protocol": 1,
                "source_id": "harness.fixture.artifact",
                "cursor": "cursor",
                "records": [{
                    "event_id": "artifact-rev-a",
                    "revision": 0,
                    "kind": "artifact_revision",
                    "time_ns": "100",
                    "identity": {"session_id": "session"},
                    "payload": payload
                }]
            });
            match serde_json::from_value::<ObservationBatch>(record) {
                Ok(batch) => {
                    let ObservationFact::ArtifactRevision(artifact) = &batch.records[0].fact else {
                        panic!("expected artifact revision fact");
                    };
                    assert!(
                        !artifact.is_valid(),
                        "invalid artifact revision metadata passed validation: {artifact:?}"
                    );
                }
                Err(error) => {
                    let message = error.to_string();
                    assert!(!message.contains("PRIVATE"));
                    assert!(!message.contains("private"));
                    assert!(!message.contains("/tmp"));
                }
            }
        }
        for payload in [
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown", "raw_payload": "PRIVATE_PAYLOAD_SENTINEL"}, "origin": "unknown"}),
            json!({"artifact_kind": "workspace", "revision": {"state": "unknown"}, "origin": "unknown", "raw_path": "PRIVATE_PATH_SENTINEL"}),
        ] {
            let record = json!({
                "type": "batch",
                "protocol": 1,
                "source_id": "harness.fixture.artifact",
                "cursor": "cursor",
                "records": [{
                    "event_id": "artifact-rev-a",
                    "revision": 0,
                    "kind": "artifact_revision",
                    "time_ns": "100",
                    "identity": {"session_id": "session"},
                    "payload": payload
                }]
            });
            let error = serde_json::from_value::<ObservationBatch>(record)
                .expect_err("unknown artifact revision fields must fail closed");
            let message = error.to_string();
            assert!(!message.contains("PRIVATE"));
        }
    }
}
