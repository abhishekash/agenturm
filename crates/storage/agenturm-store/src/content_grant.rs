//! Durable authorization state for host-controlled private source requests.

use crate::{Result, SCHEMA_VERSION, Store, StoreError};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Bounded retained user-prompt references returned by one listing.
/// The UI reports this as the retained cap; older history stays in Activity.
pub const MAX_PROMPT_REFERENCES: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum ContentKind {
    #[serde(rename = "pi.user_text")]
    PiUserText,
    #[serde(rename = "pi.edit_detail")]
    PiEditDetail,
    #[serde(rename = "pi.mcp_payload")]
    PiMcpDetail,
    #[serde(rename = "claude.mcp_payload")]
    ClaudeMcpPayload,
    #[serde(rename = "codex.user_text")]
    CodexUserText,
    #[serde(rename = "claude.user_text")]
    ClaudeUserText,
    #[serde(rename = "kiro.user_text")]
    KiroUserText,
    #[serde(rename = "opencode.user_text")]
    OpenCodeUserText,
    #[serde(rename = "codex.mcp_payload")]
    CodexMcpPayload,
    #[serde(rename = "codex.edit_detail")]
    CodexEditDetail,
    #[serde(rename = "claude.edit_detail")]
    ClaudeEditDetail,
    #[serde(rename = "opencode.edit_detail")]
    OpenCodeEditDetail,
    #[serde(rename = "codex.command_detail")]
    CodexCommandDetail,
    #[serde(rename = "telemetry.span_payload")]
    TelemetrySpanPayload,
    #[serde(rename = "eval.result_detail")]
    EvalResultDetail,
    #[serde(rename = "telemetry.log_text")]
    TelemetryLogText,
    #[serde(rename = "usage")]
    Usage,
    #[serde(rename = "trace_span")]
    TraceSpan,
    #[serde(rename = "metric_point")]
    MetricPoint,
    #[serde(rename = "trace_span_summary")]
    TraceSpanSummary,
}

impl ContentKind {
    /// Returns the stable string stored for this exact content grant kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PiUserText => "pi.user_text",
            Self::PiEditDetail => "pi.edit_detail",
            Self::PiMcpDetail => "pi.mcp_payload",
            Self::ClaudeMcpPayload => "claude.mcp_payload",
            Self::CodexUserText => "codex.user_text",
            Self::ClaudeUserText => "claude.user_text",
            Self::KiroUserText => "kiro.user_text",
            Self::OpenCodeUserText => "opencode.user_text",
            Self::CodexMcpPayload => "codex.mcp_payload",
            Self::CodexEditDetail => "codex.edit_detail",
            Self::ClaudeEditDetail => "claude.edit_detail",
            Self::OpenCodeEditDetail => "opencode.edit_detail",
            Self::CodexCommandDetail => "codex.command_detail",
            Self::TelemetrySpanPayload => "telemetry.span_payload",
            Self::EvalResultDetail => "eval.result_detail",
            Self::TelemetryLogText => "telemetry.log_text",
            Self::Usage => "usage",
            Self::TraceSpan => "trace_span",
            Self::MetricPoint => "metric_point",
            Self::TraceSpanSummary => "trace_span_summary",
        }
    }

    /// The stored observation kind that this content kind authorizes, when
    /// the mapping is unconditional. Kinds whose observation kind depends on
    /// the selected observation, or that authorize no retained observation
    /// kind, return `None` so callers fail closed.
    pub(crate) fn observation_kind_name(self) -> Option<&'static str> {
        match self {
            Self::PiUserText
            | Self::CodexUserText
            | Self::ClaudeUserText
            | Self::KiroUserText
            | Self::OpenCodeUserText => Some("message"),
            Self::CodexMcpPayload | Self::ClaudeMcpPayload => Some("mcp_call"),
            Self::CodexEditDetail | Self::ClaudeEditDetail => Some("file_edit"),
            Self::PiEditDetail | Self::OpenCodeEditDetail => Some("file_change"),
            Self::PiMcpDetail | Self::CodexCommandDetail => Some("tool"),
            Self::TelemetrySpanPayload
            | Self::EvalResultDetail
            | Self::TelemetryLogText
            | Self::Usage
            | Self::TraceSpan
            | Self::MetricPoint
            | Self::TraceSpanSummary => None,
        }
    }

    /// Resolves an exact metadata archive target without accepting a separate
    /// caller-supplied kind string or observation discriminator.
    pub(crate) const fn archive_target(self) -> Option<ArchiveTarget> {
        match self {
            Self::PiUserText
            | Self::CodexUserText
            | Self::ClaudeUserText
            | Self::KiroUserText
            | Self::OpenCodeUserText => Some(ArchiveTarget::Message),
            Self::CodexMcpPayload | Self::ClaudeMcpPayload => Some(ArchiveTarget::McpCall),
            Self::CodexEditDetail | Self::ClaudeEditDetail => Some(ArchiveTarget::FileEdit),
            Self::PiEditDetail | Self::OpenCodeEditDetail => Some(ArchiveTarget::FileChange),
            Self::PiMcpDetail | Self::CodexCommandDetail => Some(ArchiveTarget::Tool),
            Self::Usage => Some(ArchiveTarget::Usage),
            Self::TraceSpan => Some(ArchiveTarget::TraceSpan),
            Self::MetricPoint => Some(ArchiveTarget::MetricPoint),
            Self::TraceSpanSummary => Some(ArchiveTarget::TraceSpanSummary),
            Self::TelemetrySpanPayload | Self::EvalResultDetail | Self::TelemetryLogText => None,
        }
    }

    /// Returns the stable observation discriminator for an approved archive
    /// target. The target selection itself remains the typed mapping above.
    pub fn archive_target_code(self) -> Option<i64> {
        self.archive_target().map(ArchiveTarget::kind_code)
    }
}

/// Typed target for one exact archived observation kind. Keeping this enum
/// separate from the durable grant string prevents a caller from pairing one
/// content grant with an unrelated stable kind code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ArchiveTarget {
    Message,
    McpCall,
    FileEdit,
    FileChange,
    Tool,
    Usage,
    TraceSpan,
    MetricPoint,
    TraceSpanSummary,
}

impl ArchiveTarget {
    pub(crate) const fn kind_code(self) -> i64 {
        match self {
            Self::Message => crate::v2_kind::KIND_CODE_MESSAGE,
            Self::McpCall => crate::v2_kind::KIND_CODE_MCP_CALL,
            Self::FileEdit => crate::v2_kind::KIND_CODE_FILE_EDIT,
            Self::FileChange => crate::v2_kind::KIND_CODE_FILE_CHANGE,
            Self::Tool => crate::v2_kind::KIND_CODE_TOOL,
            Self::Usage => crate::v2_kind::KIND_CODE_USAGE,
            Self::TraceSpan => crate::v2_kind::KIND_CODE_TRACE_SPAN,
            Self::MetricPoint => crate::v2_kind::KIND_CODE_METRIC_POINT,
            Self::TraceSpanSummary => crate::v2_kind::KIND_CODE_TRACE_SPAN_SUMMARY,
        }
    }
}

/// An exact source and content kind, bound to a fingerprint of the trusted
/// current source configuration. The host derives the fingerprint from the
/// expected artifact and source identity. Adapters never supply this value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentGrantScope {
    source_id: ExtensionId,
    kind: ContentKind,
    source_fingerprint: [u8; 32],
}

impl ContentGrantScope {
    pub fn new(source_id: ExtensionId, kind: ContentKind, source_fingerprint: [u8; 32]) -> Self {
        Self {
            source_id,
            kind,
            source_fingerprint,
        }
    }

    pub fn source_id(&self) -> &ExtensionId {
        &self.source_id
    }

    pub fn kind(&self) -> ContentKind {
        self.kind
    }

    pub fn source_fingerprint(&self) -> [u8; 32] {
        self.source_fingerprint
    }
}

/// Authority for one exact approved source configuration. A private content
/// caller must use a fresh source scope to validate this before use and again
/// before disclosure, alongside its independent source evidence checks.
#[derive(Clone, Eq, PartialEq)]
pub struct ContentGrant {
    scope: ContentGrantScope,
    epoch: i64,
    nonce: [u8; 16],
}

impl ContentGrant {
    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    /// Binds derived evidence to this approval without exporting its nonce.
    pub fn binding_fingerprint(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"agenturm-content-approval/1");
        hash.update(self.scope.source_fingerprint);
        hash.update(self.epoch.to_be_bytes());
        hash.update(self.nonce);
        hash.finalize().into()
    }
}

impl fmt::Debug for ContentGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentGrant")
            .field("source_id", &self.scope.source_id)
            .field("kind", &self.scope.kind)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// Metadata from the exact retained user message and its admission and
/// current source checkpoints. The host independently verifies source bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserTextEvidence {
    pub cursor: String,
    pub admitted_cursor: Option<String>,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    pub revision: u32,
    pub snapshot_id: ReadSnapshot,
}

/// The exact durable MCP occurrence to be checked against a native source.
pub struct CodexOperationSelection<'a> {
    pub event_id: &'a str,
    pub revision: u32,
    pub session_id: &'a str,
    /// Exact worker: `None` is the main agent only, never all workers.
    pub worker_id: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub operation_id: &'a str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodexOperationEvidence {
    pub cursor: String,
    pub admitted_cursor: String,
    pub turn_id: String,
    pub observed_at_unix_ns: u64,
    /// The retained file-change digest, present only for `file_change`
    /// observations; other operation kinds record none.
    pub digest: Option<String>,
    /// The retained file-change count, present only for `file_change`
    /// observations; other operation kinds record none.
    pub files: Option<u16>,
}

pub(super) fn create_schema(connection: &Connection, version: i64) -> Result<()> {
    create_schema_with_archive_grants(connection, version, false)
}

/// Replaces the empty grant table created by the shared C09 installer with
/// the fresh-only format-v5 contract. Existing rows are refused so this helper
/// cannot silently migrate or relabel a v4 history.
pub(super) fn create_fresh_v5_schema(connection: &Connection) -> Result<()> {
    let rows: i64 =
        connection.query_row("SELECT COUNT(*) FROM agenturm_content_grants", [], |row| {
            row.get(0)
        })?;
    if rows != 0 {
        return Err(StoreError::Invalid(
            "format-v5 content grants require a fresh empty grant table",
        ));
    }
    connection.execute_batch("DROP TABLE agenturm_content_grants;")?;
    create_schema_with_archive_grants(connection, SCHEMA_VERSION, true)
}

fn create_schema_with_archive_grants(
    connection: &Connection,
    version: i64,
    include_archive_grants: bool,
) -> Result<()> {
    let rule = match version {
        9 => "kind = 'pi.user_text'",
        11 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text')"
        }
        12 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload')"
        }
        13 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail')"
        }
        14 | 15 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'codex.command_detail')"
        }
        16 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'codex.command_detail', 'telemetry.span_payload')"
        }
        17..=19 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail')"
        }
        20..=22 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        23 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        24 => {
            "kind IN ('pi.user_text', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'opencode.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        25 => {
            "kind IN ('pi.user_text', 'pi.edit_detail', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'opencode.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        26 => {
            "kind IN ('pi.user_text', 'pi.edit_detail', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'claude.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'opencode.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        27..=SCHEMA_VERSION if include_archive_grants => {
            "kind IN ('pi.user_text', 'pi.edit_detail', 'pi.mcp_payload', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'claude.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'opencode.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text', 'usage', 'trace_span', 'metric_point', 'trace_span_summary')"
        }
        27..=SCHEMA_VERSION => {
            "kind IN ('pi.user_text', 'pi.edit_detail', 'pi.mcp_payload', 'codex.user_text', 'claude.user_text', 'kiro.user_text', 'opencode.user_text', 'codex.mcp_payload', 'claude.mcp_payload', 'codex.edit_detail', 'claude.edit_detail', 'opencode.edit_detail', 'codex.command_detail', 'telemetry.span_payload', 'eval.result_detail', 'telemetry.log_text')"
        }
        _ => return Err(StoreError::UnsupportedSchema(version)),
    };
    connection.execute_batch(&format!(
        "CREATE TABLE agenturm_content_grants (
            source_id TEXT NOT NULL,
            kind TEXT NOT NULL CHECK ({rule}),
            source_fingerprint BLOB NOT NULL CHECK (length(source_fingerprint) = 32),
            epoch INTEGER NOT NULL CHECK (typeof(epoch) = 'integer' AND epoch > 0),
            nonce BLOB NOT NULL CHECK (length(nonce) = 16),
            enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
            PRIMARY KEY (source_id, kind)
        );"
    ))?;
    Ok(())
}

pub(super) fn create_receipt_proof_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE agenturm_content_cursor_proofs (
            request_id TEXT PRIMARY KEY NOT NULL REFERENCES agenturm_ingest_receipts(request_id),
            cursor TEXT NOT NULL
        );",
    )?;
    Ok(())
}

pub(super) fn record_receipt_proof(
    connection: &Connection,
    request_id: &str,
    cursor: &str,
) -> Result<()> {
    let proof = if let Some(native) = cursor.strip_prefix("v2:") {
        jsonl_receipt_proof(native)
    } else if let Some(native) = cursor
        .strip_prefix("oc4:")
        .or_else(|| cursor.strip_prefix("oc5:"))
    {
        sqlite_receipt_proof(native, 12)
    } else if let Some(native) = cursor.strip_prefix("oc6:") {
        sqlite_receipt_proof(native, 4)
    } else {
        None
    };
    let Some(proof) = proof else {
        return Ok(());
    };
    connection.execute(
        "INSERT INTO agenturm_content_cursor_proofs(request_id, cursor) VALUES (?1, ?2)",
        params![request_id, proof],
    )?;
    Ok(())
}

fn jsonl_receipt_proof(native: &str) -> Option<String> {
    let fields: Vec<_> = native.splitn(7, ':').collect();
    if fields.len() != 7
        || fields[..3]
            .iter()
            .any(|value| value.parse::<u64>().is_err())
        || fields[3..6].iter().any(|value| !valid_digest(value))
    {
        return None;
    }
    // Keep only the file identity, hash lengths and digests. Adapter
    // checkpoint details are deliberately absent from historical proofs.
    Some(format!("v2:{}:", fields[..6].join(":")))
}

fn sqlite_receipt_proof(native: &str, skip: usize) -> Option<String> {
    let fields: Vec<_> = native.split(':').skip(skip).collect();
    if !(1..=6).contains(&fields.len()) || fields.iter().any(|value| !valid_digest(value)) {
        return None;
    }
    Some(format!("oc4:{}", fields.join(":")))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn migrate_v10(connection: &Connection) -> Result<()> {
    migrate_grant_schema(connection, 11)?;
    create_receipt_proof_schema(connection)
}

pub(super) fn migrate_v11(connection: &Connection) -> Result<()> {
    migrate_grant_schema(connection, 12)
}

pub(super) fn migrate_v12(connection: &Connection) -> Result<()> {
    migrate_grant_schema(connection, 13)
}

pub(super) fn migrate_v13(connection: &Connection) -> Result<()> {
    migrate_grant_schema(connection, 14)
}

pub(super) fn migrate_grant_schema(connection: &Connection, version: i64) -> Result<()> {
    connection.execute_batch(
        "ALTER TABLE agenturm_content_grants RENAME TO agenturm_prior_content_grants;",
    )?;
    create_schema(connection, version)?;
    connection.execute_batch(
        "INSERT INTO agenturm_content_grants
             SELECT source_id, kind, source_fingerprint, epoch, nonce, enabled
             FROM agenturm_prior_content_grants;
         DROP TABLE agenturm_prior_content_grants;",
    )?;
    Ok(())
}

pub(super) fn disable_backup_grants(connection: &Connection) -> Result<()> {
    // Backups from read-only v8 databases have no grant state. A detached
    // snapshot keeps prior epochs but must require fresh authorization.
    if has_grant_schema(connection)? {
        connection.execute(
            "UPDATE agenturm_content_grants SET enabled = 0 WHERE enabled = 1",
            [],
        )?;
    }
    Ok(())
}

fn has_grant_schema(connection: &Connection) -> Result<bool> {
    let version =
        connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    match version {
        9..=SCHEMA_VERSION => Ok(true),
        8 => Ok(false),
        _ => Err(StoreError::UnsupportedSchema(version)),
    }
}

impl Store {
    /// Authorizes an exact host scope. Repeating the same active approval is
    /// idempotent. Re-approval or a changed fingerprint creates a fresh epoch.
    pub fn grant_content(&mut self, scope: &ContentGrantScope) -> Result<ContentGrant> {
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (epoch, nonce) = transaction.query_row(
            "INSERT INTO agenturm_content_grants
                (source_id, kind, source_fingerprint, epoch, nonce, enabled)
             VALUES (?1, ?2, ?3, 1, randomblob(16), 1)
             ON CONFLICT(source_id, kind) DO UPDATE SET
                source_fingerprint = excluded.source_fingerprint,
                epoch = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                         THEN epoch ELSE epoch + 1 END,
                nonce = CASE WHEN source_fingerprint = excluded.source_fingerprint AND enabled = 1
                         THEN nonce ELSE excluded.nonce END,
                enabled = 1
             RETURNING epoch, nonce",
            params![
                scope.source_id.as_str(),
                scope.kind.as_str(),
                scope.source_fingerprint
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        transaction.commit()?;
        Ok(ContentGrant {
            scope: scope.clone(),
            epoch,
            nonce,
        })
    }

    /// Revokes the source and kind across all bindings. Returns whether an
    /// active approval changed. The epoch is retained for future re-approval.
    /// User-text denials persist even before the first approval.
    pub fn revoke_content(&mut self, source_id: &ExtensionId, kind: ContentKind) -> Result<bool> {
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE agenturm_content_grants SET enabled = 0
             WHERE source_id = ?1 AND kind = ?2 AND enabled = 1",
            params![source_id.as_str(), kind.as_str()],
        )?;
        transaction.commit()?;
        Ok(changed != 0)
    }

    /// Revokes only the exact binding the caller named. A delayed revoke for
    /// a replaced source cannot revoke its replacement approval.
    pub fn revoke_bound_content(&mut self, scope: &ContentGrantScope) -> Result<bool> {
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE agenturm_content_grants SET enabled = 0
             WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1",
            params![
                scope.source_id.as_str(),
                scope.kind.as_str(),
                scope.source_fingerprint
            ],
        )?;
        transaction.commit()?;
        Ok(changed != 0)
    }

    /// Revokes every kind associated with this configured source ID.
    pub fn revoke_source_content(&mut self, source_id: &ExtensionId) -> Result<bool> {
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE agenturm_content_grants SET enabled = 0 WHERE source_id = ?1 AND enabled = 1",
            [source_id.as_str()],
        )?;
        transaction.commit()?;
        Ok(changed != 0)
    }

    /// Returns the approval for the exact current scope. Absent, revoked, or
    /// differently bound sources deny access.
    pub fn current_content_grant(&self, scope: &ContentGrantScope) -> Result<Option<ContentGrant>> {
        if !has_grant_schema(&self.connection)? {
            return Ok(None);
        }
        self.connection
            .query_row(
                "SELECT epoch, nonce FROM agenturm_content_grants
                 WHERE source_id = ?1 AND kind = ?2 AND source_fingerprint = ?3 AND enabled = 1",
                params![
                    scope.source_id.as_str(),
                    scope.kind.as_str(),
                    scope.source_fingerprint
                ],
                |row| {
                    Ok(ContentGrant {
                        scope: scope.clone(),
                        epoch: row.get(0)?,
                        nonce: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Re-reads current approval and rejects stale, revoked, foreign-store, or
    /// source-replacement tokens. The caller supplies its freshly checked scope.
    pub fn verify_content_grant(
        &self,
        scope: &ContentGrantScope,
        grant: &ContentGrant,
    ) -> Result<()> {
        if scope != &grant.scope || self.current_content_grant(scope)?.as_ref() != Some(grant) {
            return Err(StoreError::StaleContentGrant);
        }
        Ok(())
    }

    /// Retains the writer lease and serializes proof and delivery with
    /// admission, grants, and retention on other same-process connections.
    pub fn with_user_content_fence<T>(&self, use_current: impl FnOnce(&Self) -> T) -> Result<T> {
        self.verify_content_writer()?;
        let fence =
            rusqlite::Transaction::new_unchecked(&self.connection, TransactionBehavior::Immediate)?;
        let response = use_current(self);
        fence.rollback()?;
        Ok(response)
    }

    /// Pins one committed snapshot for grant-free local prompt proof. A
    /// read-only cockpit must not take the writer lease or block admissions
    /// while reading native prompt bytes. Writable callers retain their
    /// existing writer fence; private grant consumers must use that fence.
    pub fn with_local_prompt_snapshot<T>(&self, read: impl FnOnce(&Self) -> T) -> Result<T> {
        if !self.connection.is_readonly("main")? {
            return self.with_user_content_fence(read);
        }
        let snapshot = self.connection.unchecked_transaction()?;
        let response = read(self);
        snapshot.rollback()?;
        Ok(response)
    }

    /// Selects a retained observation and its admission proof. Older rows
    /// require their own receipt proof. Legacy rows can use the latest
    /// commit only. Call inside a local prompt snapshot through verification.
    pub fn current_user_text_evidence(
        &self,
        scope: &ContentGrantScope,
        event_id: &str,
        revision: u32,
        worker_id: Option<&str>,
    ) -> Result<Option<UserTextEvidence>> {
        let mut found = self.current_user_text_candidates(
            scope,
            Some(event_id),
            None,
            worker_id,
            Some(revision),
        )?;
        Ok(found.pop().map(|(_, evidence)| evidence))
    }

    /// Lists a bounded page of recent user messages from one session.
    /// Each entry still needs native byte proof before disclosure.
    pub fn current_user_text_references(
        &self,
        scope: &ContentGrantScope,
        session_id: &str,
        worker_id: Option<&str>,
    ) -> Result<Vec<(String, UserTextEvidence)>> {
        self.current_user_text_candidates(scope, None, Some(session_id), worker_id, None)
    }

    /// Joins the selected operation to its byte proof while the disclosure
    /// caller holds the writer fence. Operation payloads use their own grant.
    pub fn current_codex_operation_evidence(
        &self,
        scope: &ContentGrantScope,
        grant: &ContentGrant,
        selection: &CodexOperationSelection<'_>,
    ) -> Result<Option<CodexOperationEvidence>> {
        self.verify_content_writer()?;
        let observation_kind = match scope.kind {
            ContentKind::CodexMcpPayload | ContentKind::ClaudeMcpPayload => {
                scope.kind.observation_kind_name()
            }
            ContentKind::CodexEditDetail
            | ContentKind::PiEditDetail
            | ContentKind::PiMcpDetail
            | ContentKind::ClaudeEditDetail
            | ContentKind::OpenCodeEditDetail
            | ContentKind::CodexCommandDetail
                if selection.turn_id.is_some() =>
            {
                scope.kind.observation_kind_name()
            }
            _ => None,
        }
        .ok_or(StoreError::StaleContentGrant)?;
        // JSONL operations need their receipt's prefix proof. OpenCode patch
        // observations instead retain a canonical content commitment, so they
        // remain provable after cursor advances without a prompt-row proof in
        // the patch's receipt. The content verifier rechecks that commitment.
        self.verify_content_grant(scope, grant)?;
        self.connection
            .query_row(
                "SELECT state.cursor, COALESCE(proof.cursor, state.cursor), o.turn_id, o.observed_at_unix_ns,
                        json_extract(o.kind_json, '$.digest'),
                        CASE WHEN json_extract(o.kind_json, '$.files') BETWEEN 1 AND 65535
                             THEN json_extract(o.kind_json, '$.files') END
                 FROM agenturm_observations AS o
                 JOIN agenturm_source_state AS state ON state.source_id = o.source_id
                 LEFT JOIN agenturm_content_cursor_proofs AS proof ON proof.request_id = o.request_id
                 WHERE o.source_id = ?1 AND o.event_id = ?2 AND o.revision = ?3
                   AND o.session_id = ?4 AND o.operation_id = ?5
                   AND o.scope = 'session' AND ((?10 IS NULL AND o.worker_id IS NULL) OR o.worker_id = ?10) AND o.turn_id IS NOT NULL
                   AND (?6 IS NULL OR o.turn_id = ?6)
                   AND ((?8 AND (state.cursor GLOB 'oc5:*' OR state.cursor GLOB 'oc6:*:p:*')) OR (NOT ?8 AND (proof.cursor GLOB 'v2:*' OR (state.cursor GLOB 'v2:*' AND o.request_id = (
                       SELECT newest.request_id FROM agenturm_history_batches AS newest
                       JOIN agenturm_ingest_receipts AS receipt USING (request_id)
                       WHERE receipt.source_id = o.source_id ORDER BY newest.sequence DESC LIMIT 1
                   )))))
                   AND json_extract(o.kind_json, '$.kind') = ?7
                   AND (?7 <> 'tool' OR json_extract(o.kind_json, '$.category') =
                        CASE WHEN ?9 THEN 'mcp' ELSE 'shell' END)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations AS newer
                       WHERE newer.source_id = o.source_id AND newer.event_id = o.event_id
                             AND newer.revision > o.revision
                       UNION ALL
                       SELECT 1 FROM agenturm_retired_observations AS newer
                       WHERE newer.source_id = o.source_id AND newer.event_id = o.event_id
                             AND newer.revision > o.revision
                   )",
                params![
                    scope.source_id.as_str(),
                    selection.event_id,
                    selection.revision,
                    selection.session_id,
                    selection.operation_id,
                    selection.turn_id,
                    observation_kind,
                    matches!(scope.kind, ContentKind::OpenCodeEditDetail),
                    matches!(scope.kind, ContentKind::PiMcpDetail),
                    selection.worker_id,
                ],
                |row| {
                    Ok(CodexOperationEvidence {
                        cursor: row.get(0)?,
                        admitted_cursor: row.get(1)?,
                        turn_id: row.get(2)?,
                        observed_at_unix_ns: row.get(3)?,
                        digest: row.get(4)?,
                        files: row.get::<_, Option<i64>>(5)?.and_then(|files| u16::try_from(files).ok()),
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    /// Checks the held content writer lease against its current database path.
    pub fn verify_content_writer(&self) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self.writer_lease.is_none() {
            return Err(StoreError::WriterLease(std::io::Error::other(
                "Prompt preview requires a writer lease",
            )));
        }
        self.verify_write_admission()
    }

    fn current_user_text_candidates(
        &self,
        scope: &ContentGrantScope,
        event_id: Option<&str>,
        session_id: Option<&str>,
        worker_id: Option<&str>,
        revision: Option<u32>,
    ) -> Result<Vec<(String, UserTextEvidence)>> {
        if !self.connection.is_readonly("main")? {
            self.verify_content_writer()?;
        }
        if matches!(
            scope.kind,
            ContentKind::PiEditDetail
                | ContentKind::PiMcpDetail
                | ContentKind::ClaudeMcpPayload
                | ContentKind::CodexMcpPayload
                | ContentKind::CodexEditDetail
                | ContentKind::ClaudeEditDetail
                | ContentKind::OpenCodeEditDetail
                | ContentKind::CodexCommandDetail
                | ContentKind::TelemetrySpanPayload
                | ContentKind::EvalResultDetail
        ) {
            return Err(StoreError::StaleContentGrant);
        }
        if !matches!(
            scope.kind,
            ContentKind::PiUserText
                | ContentKind::CodexUserText
                | ContentKind::ClaudeUserText
                | ContentKind::KiroUserText
                | ContentKind::OpenCodeUserText
        ) {
            return Err(StoreError::StaleContentGrant);
        }
        let version = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
        if !(28..=SCHEMA_VERSION).contains(&version) {
            return Err(StoreError::UnsupportedSchema(version));
        }
        let opencode = scope.kind == ContentKind::OpenCodeUserText;
        let (snapshot_id, watermark) =
            crate::retention::resolve_read_snapshot(&self.connection, None)?;
        let mut statement = self.connection.prepare(
            "SELECT o.event_id, state.cursor, o.session_id, o.worker_id, o.turn_id,
                    o.observed_at_unix_ns, o.revision, proof.cursor
             FROM agenturm_observations AS o
             JOIN agenturm_source_state AS state ON state.source_id = o.source_id
             JOIN agenturm_history_batches AS admission ON admission.request_id = o.request_id
             LEFT JOIN agenturm_content_cursor_proofs AS proof ON proof.request_id = o.request_id
                AND ((?7 AND proof.cursor GLOB 'oc4:*') OR (NOT ?7 AND proof.cursor GLOB 'v2:*'))
             WHERE o.source_id = ?1 AND (?2 IS NULL OR o.event_id = ?2) AND (?3 IS NULL OR o.revision = ?3)
               AND (?4 IS NULL OR o.session_id = ?4 OR (?5 IS NOT NULL AND o.session_id = ?5))
               AND ((?5 IS NULL AND o.worker_id IS NULL) OR o.worker_id = ?5)
               AND o.scope = 'session' AND o.turn_id IS NOT NULL AND o.operation_id IS NULL
               AND json_extract(o.kind_json, '$.kind') = 'message'
               AND json_extract(o.kind_json, '$.role') = 'user'
               AND admission.sequence <= ?8
               AND (proof.request_id IS NOT NULL OR ((NOT ?7 OR state.cursor GLOB 'oc3:*') AND o.request_id = (
                   SELECT newest.request_id FROM agenturm_history_batches AS newest
                   JOIN agenturm_ingest_receipts AS receipt USING (request_id)
                   WHERE receipt.source_id = ?1 ORDER BY newest.sequence DESC LIMIT 1
               )))
               AND NOT EXISTS (
                   SELECT 1 FROM agenturm_observations AS newer
                   WHERE newer.source_id = o.source_id AND newer.event_id = o.event_id
                         AND newer.revision > o.revision
                         AND NOT (?7 AND ?2 IS NOT NULL AND proof.request_id IS NOT NULL)
                   UNION ALL
                   SELECT 1 FROM agenturm_retired_observations AS newer
                   WHERE newer.source_id = o.source_id AND newer.event_id = o.event_id
                         AND newer.revision > o.revision
               )
             ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
             LIMIT ?6",
        )?;
        let rows = statement.query_map(
            params![
                scope.source_id.as_str(),
                event_id,
                revision,
                session_id,
                worker_id,
                MAX_PROMPT_REFERENCES,
                opencode,
                watermark,
            ],
            |row| {
                let evidence = UserTextEvidence {
                    cursor: row.get(1)?,
                    session_id: row.get(2)?,
                    worker_id: row.get(3)?,
                    turn_id: row.get(4)?,
                    observed_at_unix_ns: row.get(5)?,
                    revision: row.get(6)?,
                    admitted_cursor: row.get(7)?,
                    snapshot_id,
                };
                Ok((row.get(0)?, evidence))
            },
        )?;
        let mut found = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        found.reverse();
        Ok(found)
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn archive_targets_are_typed_exact_and_leave_private_text_unmapped() {
        let mappings = [
            (
                ContentKind::Usage,
                "usage",
                ArchiveTarget::Usage,
                crate::v2_kind::KIND_CODE_USAGE,
            ),
            (
                ContentKind::TraceSpan,
                "trace_span",
                ArchiveTarget::TraceSpan,
                crate::v2_kind::KIND_CODE_TRACE_SPAN,
            ),
            (
                ContentKind::MetricPoint,
                "metric_point",
                ArchiveTarget::MetricPoint,
                crate::v2_kind::KIND_CODE_METRIC_POINT,
            ),
            (
                ContentKind::TraceSpanSummary,
                "trace_span_summary",
                ArchiveTarget::TraceSpanSummary,
                crate::v2_kind::KIND_CODE_TRACE_SPAN_SUMMARY,
            ),
        ];
        for (kind, stored_name, target, code) in mappings {
            assert_eq!(kind.as_str(), stored_name);
            assert_eq!(
                serde_json::to_value(kind).expect("serialize grant kind"),
                serde_json::Value::String(stored_name.to_owned())
            );
            assert_eq!(kind.archive_target(), Some(target));
            assert_eq!(target.kind_code(), code);
            assert_eq!(kind.archive_target_code(), Some(code));
            assert_eq!(
                crate::v2_kind::kind_spec(code)
                    .expect("known archive target")
                    .name,
                stored_name
            );
        }

        assert_eq!(
            ContentKind::TelemetrySpanPayload.archive_target(),
            None,
            "attached telemetry input/output is a private-text grant, not an archive target"
        );
        assert_eq!(ContentKind::EvalResultDetail.archive_target(), None);
        assert_eq!(ContentKind::TelemetryLogText.archive_target(), None);

        // Existing operation mappings stay identical.
        assert_eq!(
            ContentKind::CodexMcpPayload.archive_target(),
            Some(ArchiveTarget::McpCall)
        );
        assert_eq!(
            ContentKind::ClaudeEditDetail.archive_target(),
            Some(ArchiveTarget::FileEdit)
        );
        assert_eq!(
            ContentKind::PiEditDetail.archive_target(),
            Some(ArchiveTarget::FileChange)
        );
        assert_eq!(
            ContentKind::PiMcpDetail.archive_target(),
            Some(ArchiveTarget::Tool)
        );
        assert_eq!(
            ContentKind::CodexCommandDetail.archive_target(),
            Some(ArchiveTarget::Tool)
        );
    }

    #[test]
    fn fresh_v5_grant_schema_alone_accepts_the_four_metadata_kinds() {
        let make_connection = || {
            let connection = Connection::open_in_memory().unwrap();
            connection.execute_batch("PRAGMA user_version=36;").unwrap();
            connection
        };
        let insert_grant = |connection: &Connection, kind: &str| {
            connection.execute(
                "INSERT INTO agenturm_content_grants
                 (source_id, kind, source_fingerprint, epoch, nonce, enabled)
                 VALUES ('fixture.source', ?1, zeroblob(32), 1, zeroblob(16), 1)",
                [kind],
            )
        };

        let legacy = make_connection();
        create_schema(&legacy, SCHEMA_VERSION).unwrap();
        for kind in ["usage", "trace_span", "metric_point", "trace_span_summary"] {
            assert!(
                insert_grant(&legacy, kind).is_err(),
                "legacy/v4 grant schema must not accept {kind}"
            );
        }
        assert!(insert_grant(&legacy, "codex.user_text").is_ok());
        assert!(create_fresh_v5_schema(&legacy).is_err());
        assert!(
            insert_grant(&legacy, "trace_span").is_err(),
            "a populated v4 grant table must not be widened in place"
        );

        let fresh_v5 = make_connection();
        create_schema(&fresh_v5, SCHEMA_VERSION).unwrap();
        create_fresh_v5_schema(&fresh_v5).unwrap();
        for kind in ["usage", "trace_span", "metric_point", "trace_span_summary"] {
            assert!(
                insert_grant(&fresh_v5, kind).is_ok(),
                "fresh-v5 grant schema must accept {kind}"
            );
        }
        for unsupported in ["credit_usage", "reported_cost", "span_token_usage"] {
            assert!(
                insert_grant(&fresh_v5, unsupported).is_err(),
                "fresh-v5 must not grant {unsupported}"
            );
        }
    }

    fn scratch(case: &str) -> PathBuf {
        use std::io::ErrorKind;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let directory = std::env::temp_dir().join(format!(
                "agenturm-{case}-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&directory) {
                Ok(()) => {
                    return fs::canonicalize(&directory)
                        .expect("canonicalize content grant test scratch root");
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create content grant test scratch root: {error}"),
            }
        }
    }

    #[test]
    fn worker_prompt_candidates_exclude_siblings_and_root_messages() {
        use agenturm_kernel::{
            Observation, ObservationIdentity, ObservationKind, ObservationStore,
        };

        let directory = scratch("worker-prompt-candidates");
        let db = directory.join("history.sqlite");
        let mut store = Store::open(&db).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let scope = ContentGrantScope::new(source.clone(), ContentKind::CodexUserText, [6; 32]);
        let observations = [
            ("root-message", None, "root-turn", 1),
            ("worker-a-message", Some("worker-a"), "worker-a-turn", 2),
            ("worker-b-message", Some("worker-b"), "worker-b-turn", 3),
        ]
        .into_iter()
        .map(|(event_id, worker, turn, timestamp)| {
            let mut identity = ObservationIdentity::session("root-session");
            identity.worker_id = worker.map(str::to_owned);
            identity.turn_id = Some(turn.into());
            Observation {
                harness_id: source.clone(),
                event_id: event_id.into(),
                revision: 0,
                identity,
                observed_at_unix_ns: timestamp,
                kind: ObservationKind::Message {
                    role: "user".into(),
                },
            }
        })
        .collect::<Vec<_>>();
        let cursor = format!(
            "v2:1:2:3:{}:{}:{}:opaque",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64)
        );
        store
            .commit(source.as_str(), None, &cursor, &observations)
            .unwrap();
        let references = store
            .with_user_content_fence(|store| {
                store
                    .current_user_text_references(&scope, "root-session", Some("worker-a"))
                    .unwrap()
            })
            .unwrap();
        assert_eq!(references.len(), 1);
        assert_eq!(references[0].0, "worker-a-message");
        assert_eq!(references[0].1.worker_id.as_deref(), Some("worker-a"));
        let root_references = store
            .with_user_content_fence(|store| {
                store
                    .current_user_text_references(&scope, "root-session", None)
                    .unwrap()
            })
            .unwrap();
        assert_eq!(root_references.len(), 1);
        assert_eq!(root_references[0].0, "root-message");
        assert_eq!(root_references[0].1.worker_id, None);
        assert!(
            store
                .with_user_content_fence(|store| {
                    store
                        .current_user_text_evidence(&scope, "worker-a-message", 0, None)
                        .unwrap()
                })
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .with_user_content_fence(|store| {
                    store
                        .current_user_text_evidence(&scope, "worker-b-message", 0, Some("worker-a"))
                        .unwrap()
                })
                .unwrap()
                .is_none()
        );
        drop(store);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn command_only_receipts_remain_provable_after_followup_and_unrelated_pruning() {
        use agenturm_kernel::{
            Observation, ObservationIdentity, ObservationKind, ObservationStore,
        };
        let directory = scratch("command-only");
        let db = directory.join("history.sqlite");
        let mut store = Store::open(&db).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let scope =
            ContentGrantScope::new(source.clone(), ContentKind::CodexCommandDetail, [7; 32]);
        let grant = store.grant_content(&scope).unwrap();
        let cursor = format!(
            "v2:1:2:3:{}:{}:{}:opaque",
            "a".repeat(64),
            "b".repeat(64),
            "c".repeat(64)
        );
        let mut identity = ObservationIdentity::session("session-one");
        identity.turn_id = Some("turn-one".into());
        identity.operation_id = Some("command-one".into());
        let command = Observation {
            harness_id: source.clone(),
            event_id: "command-event".into(),
            revision: 0,
            identity,
            observed_at_unix_ns: 30,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "succeeded".into(),
            },
        };
        store
            .commit(source.as_str(), None, &cursor, &[command])
            .unwrap();
        let selection = CodexOperationSelection {
            session_id: "session-one",
            worker_id: None,
            event_id: "command-event",
            revision: 0,
            operation_id: "command-one",
            turn_id: Some("turn-one"),
        };
        let proven = |store: &Store| {
            store
                .with_user_content_fence(|store| {
                    store
                        .current_codex_operation_evidence(&scope, &grant, &selection)
                        .unwrap()
                        .is_some()
                })
                .unwrap()
        };
        assert!(proven(&store));
        // Older v14 stores did not retain proofs for command-only batches.
        // Only their latest batch may use its current native cursor as proof.
        store
            .connection
            .execute("DELETE FROM agenturm_content_cursor_proofs", [])
            .unwrap();
        assert!(proven(&store));
        let command = Observation {
            harness_id: source.clone(),
            event_id: "command-event-two".into(),
            revision: 0,
            identity: ObservationIdentity::session("session-two"),
            observed_at_unix_ns: 31,
            kind: ObservationKind::SessionStarted,
        };
        // Record the original proof again as new collection now does, then
        // advance the source beyond it with a non-content batch.
        let receipt: String = store
            .connection
            .query_row(
                "SELECT request_id FROM agenturm_history_batches ORDER BY sequence DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        record_receipt_proof(&store.connection, &receipt, &cursor).unwrap();
        store
            .commit(source.as_str(), Some(&cursor), "followup", &[command])
            .unwrap();
        let unrelated = Observation {
            harness_id: ExtensionId::parse("harness.pi").unwrap(),
            event_id: "old-unrelated".into(),
            revision: 0,
            identity: ObservationIdentity::session("other"),
            observed_at_unix_ns: 1,
            kind: ObservationKind::SessionStarted,
        };
        store
            .commit("harness.pi", None, "one", &[unrelated])
            .unwrap();
        assert_eq!(
            store
                .prune_observations_before(20)
                .unwrap()
                .removed_observations,
            1
        );
        assert!(proven(&store));
        store.prune_observations_before(31).unwrap();
        assert!(!proven(&store));
        drop(store);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn content_delivery_serializes_same_process_revocation() {
        let directory = scratch("content-fence");
        let db = directory.join("history.sqlite");
        let mut authorizer = Store::open(&db).unwrap();
        let mut revoker = Store::open(&db).unwrap();
        revoker.connection.busy_timeout(Duration::ZERO).unwrap();
        let source = ExtensionId::parse("harness.pi").unwrap();
        let scope = ContentGrantScope::new(source.clone(), ContentKind::PiUserText, [7; 32]);
        let grant = authorizer.grant_content(&scope).unwrap();
        authorizer
            .with_user_content_fence(|store| {
                assert!(matches!(
                    revoker.revoke_content(&source, ContentKind::PiUserText),
                    Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(err, _)))
                        if err.code == rusqlite::ErrorCode::DatabaseBusy
                ));
                store.verify_content_grant(&scope, &grant).unwrap();
            })
            .unwrap();
        assert!(
            revoker
                .revoke_content(&source, ContentKind::PiUserText)
                .unwrap()
        );
        assert!(matches!(
            authorizer.verify_content_grant(&scope, &grant),
            Err(StoreError::StaleContentGrant)
        ));
        drop(revoker);
        drop(authorizer);
        fs::remove_dir_all(directory).unwrap();
    }
}
