//! Dormant D04 compaction primitive for the explicit compact-v4 candidate.
//!
//! This module is intentionally not declared from `lib.rs` and is not wired
//! into admission, maintenance, or ordinary readers. D05 must first make
//! ordinary history and replay resolution archive-aware before a caller may
//! activate this primitive. The direct transaction API exists for isolated
//! candidate tests and for that later integration.
//!
//! One batch performs a bounded read selection, prepares envelopes and D02
//! frames without a writer transaction, then opens `BEGIN IMMEDIATE` and
//! revalidates the exact candidate fingerprints, grant, retention barrier,
//! snapshot/incarnation and correction status. Block insertion, locator
//! transitions and hot-row deletion then share one atomic transaction.
//!
//! Compaction stores only the admitted observation's `kind_json` metadata.
//! Attached telemetry input/output text in `agenturm_telemetry_payloads` is
//! intentionally outside this format and is never selected or archived here.

#[cfg(not(test))]
use crate::ContentKind;
#[cfg(not(test))]
use crate::MetadataGrantKind;
use crate::evidence_blocks::{self, EvidenceArchiveAssignment, EvidenceOwner, EvidenceRecord};
use crate::evidence_envelope::EvidenceEnvelopeV4;
#[cfg(test)]
use agenturm_store::ContentKind;
#[cfg(test)]
use agenturm_store::MetadataGrantKind;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::fmt::{self, Display, Formatter};

/// One bounded D04 batch is limited to 512 KiB of prepared envelopes, which
/// D02 may encode as one to three codec-bounded blocks for a single owner.
pub(crate) const MAX_COMPACTION_BATCH_RECORDS: usize = 128;
/// Bounds the sum of prepared envelope bytes, not just the selected row count.
pub(crate) const MAX_COMPACTION_BATCH_BYTES: usize = 512 * 1024;
const MAX_PROTECTED_REVISIONS: usize = 128;
const MAX_SELECTION_HEADERS: usize = MAX_COMPACTION_BATCH_RECORDS + MAX_PROTECTED_REVISIONS;
const MAX_COMPACTION_PAYLOAD_BYTES: usize = crate::evidence_envelope::MAX_PAYLOAD_BYTES;

/// One archiveable grant identity paired with its exact stable observation
/// discriminator. Callers select a typed variant, never a free string/code pair.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ArchiveGrantTarget {
    PiUserText,
    CodexUserText,
    ClaudeUserText,
    KiroUserText,
    OpenCodeUserText,
    CodexMcpPayload,
    ClaudeMcpPayload,
    CodexEditDetail,
    ClaudeEditDetail,
    PiEditDetail,
    OpenCodeEditDetail,
    PiMcpDetail,
    CodexCommandDetail,
    Usage,
    TraceSpan,
    MetricPoint,
    TraceSpanSummary,
}

impl ArchiveGrantTarget {
    pub(crate) fn from_content(kind: ContentKind) -> Option<Self> {
        match kind {
            ContentKind::PiUserText => Some(Self::PiUserText),
            ContentKind::CodexUserText => Some(Self::CodexUserText),
            ContentKind::ClaudeUserText => Some(Self::ClaudeUserText),
            ContentKind::KiroUserText => Some(Self::KiroUserText),
            ContentKind::OpenCodeUserText => Some(Self::OpenCodeUserText),
            ContentKind::CodexMcpPayload => Some(Self::CodexMcpPayload),
            ContentKind::ClaudeMcpPayload => Some(Self::ClaudeMcpPayload),
            ContentKind::CodexEditDetail => Some(Self::CodexEditDetail),
            ContentKind::ClaudeEditDetail => Some(Self::ClaudeEditDetail),
            ContentKind::PiEditDetail => Some(Self::PiEditDetail),
            ContentKind::OpenCodeEditDetail => Some(Self::OpenCodeEditDetail),
            ContentKind::PiMcpDetail => Some(Self::PiMcpDetail),
            ContentKind::CodexCommandDetail => Some(Self::CodexCommandDetail),
            ContentKind::TelemetrySpanPayload
            | ContentKind::EvalResultDetail
            | ContentKind::TelemetryLogText => None,
        }
    }

    pub(crate) const fn from_metadata(kind: MetadataGrantKind) -> Self {
        match kind {
            MetadataGrantKind::Usage => Self::Usage,
            MetadataGrantKind::TraceSpan => Self::TraceSpan,
            MetadataGrantKind::MetricPoint => Self::MetricPoint,
            MetadataGrantKind::TraceSpanSummary => Self::TraceSpanSummary,
        }
    }

    pub(crate) const fn grant_kind(self) -> &'static str {
        match self {
            Self::PiUserText => "pi.user_text",
            Self::CodexUserText => "codex.user_text",
            Self::ClaudeUserText => "claude.user_text",
            Self::KiroUserText => "kiro.user_text",
            Self::OpenCodeUserText => "opencode.user_text",
            Self::CodexMcpPayload => "codex.mcp_payload",
            Self::ClaudeMcpPayload => "claude.mcp_payload",
            Self::CodexEditDetail => "codex.edit_detail",
            Self::ClaudeEditDetail => "claude.edit_detail",
            Self::PiEditDetail => "pi.edit_detail",
            Self::OpenCodeEditDetail => "opencode.edit_detail",
            Self::PiMcpDetail => "pi.mcp_payload",
            Self::CodexCommandDetail => "codex.command_detail",
            Self::Usage => "usage",
            Self::TraceSpan => "trace_span",
            Self::MetricPoint => "metric_point",
            Self::TraceSpanSummary => "trace_span_summary",
        }
    }

    pub(crate) const fn observation_kind_code(self) -> i64 {
        match self {
            Self::PiUserText
            | Self::CodexUserText
            | Self::ClaudeUserText
            | Self::KiroUserText
            | Self::OpenCodeUserText => crate::v2_kind::KIND_CODE_MESSAGE,
            Self::CodexMcpPayload | Self::ClaudeMcpPayload => crate::v2_kind::KIND_CODE_MCP_CALL,
            Self::CodexEditDetail | Self::ClaudeEditDetail => crate::v2_kind::KIND_CODE_FILE_EDIT,
            Self::PiEditDetail | Self::OpenCodeEditDetail => crate::v2_kind::KIND_CODE_FILE_CHANGE,
            Self::PiMcpDetail | Self::CodexCommandDetail => crate::v2_kind::KIND_CODE_TOOL,
            Self::Usage => crate::v2_kind::KIND_CODE_USAGE,
            Self::TraceSpan => crate::v2_kind::KIND_CODE_TRACE_SPAN,
            Self::MetricPoint => crate::v2_kind::KIND_CODE_METRIC_POINT,
            Self::TraceSpanSummary => crate::v2_kind::KIND_CODE_TRACE_SPAN_SUMMARY,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Internal compaction authority assembled from the active history grant
/// contract. It is not constructed from the public V5 `MetadataGrant` API;
/// that API remains persistence-only until a separate activation task bridges
/// the grant identities and proves the authentic compaction path.
pub(crate) struct HistoryCompactionGrant {
    pub(crate) source_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) target: ArchiveGrantTarget,
    pub(crate) source_fingerprint: [u8; 32],
    pub(crate) epoch: i64,
    pub(crate) nonce: [u8; 16],
}

impl HistoryCompactionGrant {
    fn owner(&self) -> Result<EvidenceOwner, HistoryCompactionError> {
        if self.epoch <= 0 {
            return Err(HistoryCompactionError::InvalidRequest(
                "content grant epoch is not positive",
            ));
        }
        let mut hash = Sha256::new();
        hash.update(b"agenturm-content-approval/1");
        hash.update(self.source_fingerprint);
        hash.update(self.epoch.to_be_bytes());
        hash.update(self.nonce);
        let access_domain = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        EvidenceOwner::new(
            self.source_id.clone(),
            self.session_id.clone(),
            access_domain,
        )
        .map_err(HistoryCompactionError::EvidenceBlock)
    }
}

/// Snapshot token supplied by a caller that wants compaction fenced to a
/// particular history view. If absent, the newest snapshot is selected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactionSnapshot {
    pub(crate) snapshot_id: u64,
    pub(crate) incarnation: String,
}

/// An exact revision temporarily protected from archival by an in-memory pin.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct PinnedRevision {
    pub(crate) event_id: String,
    pub(crate) revision: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HistoryCompactionOutcome {
    pub(crate) selected_records: usize,
    pub(crate) archived_records: usize,
    pub(crate) oversized_records: usize,
    pub(crate) committed: bool,
    pub(crate) snapshot: CompactionSnapshot,
}

#[derive(Debug)]
pub(crate) enum HistoryCompactionError {
    InvalidRequest(&'static str),
    InvalidStoredState(&'static str),
    GrantChanged,
    SnapshotExpired,
    StaleCandidate,
    EvidenceBlock(evidence_blocks::EvidenceBlockError),
    Envelope(crate::evidence_envelope::EnvelopeError),
    Sqlite(rusqlite::Error),
    InjectedFailure,
}

impl Display for HistoryCompactionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(message) => {
                write!(formatter, "invalid history compaction request: {message}")
            }
            Self::InvalidStoredState(message) => {
                write!(
                    formatter,
                    "invalid stored history compaction state: {message}"
                )
            }
            Self::GrantChanged => formatter.write_str("history compaction grant changed"),
            Self::SnapshotExpired => {
                formatter.write_str("history compaction snapshot is expired or replaced")
            }
            Self::StaleCandidate => {
                formatter.write_str("history compaction candidate changed; retry later")
            }
            Self::EvidenceBlock(error) => Display::fmt(error, formatter),
            Self::Envelope(error) => Display::fmt(error, formatter),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::InjectedFailure => formatter.write_str("injected history compaction failure"),
        }
    }
}

impl std::error::Error for HistoryCompactionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::EvidenceBlock(error) => Some(error),
            Self::Envelope(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for HistoryCompactionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<evidence_blocks::EvidenceBlockError> for HistoryCompactionError {
    fn from(error: evidence_blocks::EvidenceBlockError) -> Self {
        Self::EvidenceBlock(error)
    }
}

impl From<crate::evidence_envelope::EnvelopeError> for HistoryCompactionError {
    fn from(error: crate::evidence_envelope::EnvelopeError) -> Self {
        Self::Envelope(error)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SnapshotFence {
    snapshot: CompactionSnapshot,
    watermark: i64,
    minimum_snapshot_id: i64,
    snapshot_offset: i64,
    retention_cutoff_unix_ns: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Candidate {
    source_key: i64,
    session_key: Option<i64>,
    scope: String,
    session_id: Option<String>,
    event_id: String,
    revision: u32,
    history_sequence: u64,
    event_digest: [u8; 32],
    operation_id: Option<String>,
    observed_at_unix_ns: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    kind_code: i64,
    state_code: Option<i64>,
    kind_json: String,
}

#[derive(Clone, Debug)]
struct CandidateHeader {
    source_key: i64,
    session_key: Option<i64>,
    scope: String,
    session_id: Option<String>,
    event_id: String,
    revision: u32,
    history_sequence: u64,
    event_digest: [u8; 32],
    operation_id: Option<String>,
    observed_at_unix_ns: u64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    kind_code: i64,
    state_code: Option<i64>,
    kind_json_bytes: usize,
}

#[derive(Clone, Debug)]
struct EncodedCandidate {
    candidate: Candidate,
    envelope: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    Selection,
    Encoding,
    BlockInsert,
    LocatorUpdate,
    HotDelete,
    Commit,
}

/// Performs one bounded candidate batch. This is deliberately an internal,
/// unwired primitive: a future live caller must also enforce the compact-store
/// writer lease and private-storage admission before calling it, and D05 must
/// first update ordinary read/replay paths to resolve archived locators.
pub(crate) fn compact_one_batch(
    connection: &mut Connection,
    grant: &HistoryCompactionGrant,
    cold_before_unix_ns: u64,
    snapshot: Option<&CompactionSnapshot>,
    pinned_revisions: &[PinnedRevision],
) -> Result<HistoryCompactionOutcome, HistoryCompactionError> {
    compact_one_batch_with_hook(
        connection,
        grant,
        cold_before_unix_ns,
        snapshot,
        pinned_revisions,
        |_| {},
    )
}

pub(crate) fn compact_one_batch_with_hook(
    connection: &mut Connection,
    grant: &HistoryCompactionGrant,
    cold_before_unix_ns: u64,
    snapshot: Option<&CompactionSnapshot>,
    pinned_revisions: &[PinnedRevision],
    mut hook: impl FnMut(Phase),
) -> Result<HistoryCompactionOutcome, HistoryCompactionError> {
    if cold_before_unix_ns > i64::MAX as u64 {
        return Err(HistoryCompactionError::InvalidRequest(
            "cold-history cutoff exceeds SQLite time",
        ));
    }
    if pinned_revisions.len() > MAX_PROTECTED_REVISIONS {
        return Err(HistoryCompactionError::InvalidRequest(
            "protected revision list exceeds its bound",
        ));
    }
    let pins = pinned_revisions
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if pins.len() != pinned_revisions.len() {
        return Err(HistoryCompactionError::InvalidRequest(
            "protected revision list contains duplicates",
        ));
    }
    let kind_code = observation_kind_for_grant(grant)?;
    let owner = grant.owner()?;
    let cutoff = i64::try_from(cold_before_unix_ns).map_err(|_| {
        HistoryCompactionError::InvalidRequest("cold-history cutoff exceeds SQLite time")
    })?;

    // Selection holds only a deferred read snapshot. The transaction is
    // committed before envelope/block encoding starts.
    let (fence, selected) = {
        let transaction = connection.unchecked_transaction()?;
        verify_grant(&transaction, grant)?;
        let fence = read_snapshot_fence(&transaction, snapshot)?;
        let source_key = source_key_for(&transaction, grant)?;
        let session_key = session_key_for(&transaction, source_key, grant.session_id.as_deref())?;
        let headers = select_headers(
            &transaction,
            source_key,
            session_key,
            kind_code,
            cutoff,
            fence.watermark,
        )?;
        let mut selected = Vec::with_capacity(MAX_COMPACTION_BATCH_RECORDS);
        let mut total_bytes = 0usize;
        for header in headers {
            if pins.contains(&PinnedRevision {
                event_id: header.event_id.clone(),
                revision: header.revision,
            }) {
                continue;
            }
            let payload = read_candidate_kind_json(&transaction, &header)?;
            let envelope = make_envelope(&header, &payload)?;
            let encoded_envelope = envelope.encode()?;
            let bytes = encoded_envelope.len();
            if bytes > MAX_COMPACTION_BATCH_BYTES
                || total_bytes
                    .checked_add(bytes)
                    .is_none_or(|next| next > MAX_COMPACTION_BATCH_BYTES)
            {
                continue;
            }
            total_bytes += bytes;
            selected.push(EncodedCandidate {
                candidate: Candidate {
                    source_key: header.source_key,
                    session_key: header.session_key,
                    scope: header.scope,
                    session_id: header.session_id,
                    event_id: header.event_id,
                    revision: header.revision,
                    history_sequence: header.history_sequence,
                    event_digest: header.event_digest,
                    operation_id: header.operation_id,
                    observed_at_unix_ns: header.observed_at_unix_ns,
                    worker_id: header.worker_id,
                    turn_id: header.turn_id,
                    kind_code: header.kind_code,
                    state_code: header.state_code,
                    kind_json: payload,
                },
                envelope: encoded_envelope,
            });
            if selected.len() == MAX_COMPACTION_BATCH_RECORDS {
                break;
            }
        }
        transaction.commit()?;
        (fence, selected)
    };
    hook(Phase::Selection);
    #[cfg(test)]
    maybe_fault(Phase::Selection)?;

    let selected_count = selected.len();
    if selected.is_empty() {
        return Ok(HistoryCompactionOutcome {
            selected_records: 0,
            archived_records: 0,
            oversized_records: 0,
            committed: false,
            snapshot: fence.snapshot,
        });
    }

    let records = selected
        .iter()
        .map(|item| {
            EvidenceRecord::new(
                owner.clone(),
                item.candidate.observed_at_unix_ns,
                item.envelope.clone(),
            )
        })
        .collect::<Vec<_>>();
    let archived_at_unix_ns = current_unix_time_ns()?;
    // This is the only compression step. It runs after the selection read
    // transaction has ended and before BEGIN IMMEDIATE is acquired.
    let prepared = evidence_blocks::prepare_evidence_records(&records, archived_at_unix_ns)?;
    hook(Phase::Encoding);
    #[cfg(test)]
    maybe_fault(Phase::Encoding)?;

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_grant(&transaction, grant)?;
    revalidate_snapshot_fence(&transaction, &fence)?;
    let source_key = source_key_for(&transaction, grant)?;
    let session_key = session_key_for(&transaction, source_key, grant.session_id.as_deref())?;
    if selected.iter().any(|item| {
        item.candidate.source_key != source_key || item.candidate.session_key != session_key
    }) {
        return Err(HistoryCompactionError::StaleCandidate);
    }
    for item in &selected {
        let current = read_exact_candidate(
            &transaction,
            source_key,
            session_key,
            &item.candidate.event_id,
            item.candidate.revision,
            kind_code,
        )?;
        if current.as_ref() != Some(&item.candidate)
            || !is_still_eligible(
                &transaction,
                &item.candidate,
                kind_code,
                cutoff,
                fence.watermark,
                &pins,
            )?
        {
            return Err(HistoryCompactionError::StaleCandidate);
        }
    }
    // Selection and encoding intentionally happen before BEGIN IMMEDIATE. The
    // process-crash test checkpoints for those completed stages are deferred
    // until the write transaction is open, so every precommit crash probe
    // exercises SQLite recovery from an in-flight transaction.
    #[cfg(test)]
    {
        test_faults::pause_if_requested(Phase::Selection, &transaction);
        test_faults::pause_if_requested(Phase::Encoding, &transaction);
    }

    let archived = evidence_blocks::insert_prepared_evidence_records_in(&transaction, prepared)?;
    if archived.assignments.is_empty() {
        drop(transaction);
        return Ok(HistoryCompactionOutcome {
            selected_records: selected_count,
            archived_records: 0,
            oversized_records: archived.report.oversized.len(),
            committed: false,
            snapshot: fence.snapshot,
        });
    }
    hook(Phase::BlockInsert);
    #[cfg(test)]
    {
        maybe_fault(Phase::BlockInsert)?;
        test_faults::pause_if_requested(Phase::BlockInsert, &transaction);
    }

    for EvidenceArchiveAssignment {
        input_index,
        block_id,
        slot,
    } in &archived.assignments
    {
        let Some(item) = selected.get(*input_index) else {
            return Err(HistoryCompactionError::InvalidStoredState(
                "D02 returned an assignment outside the selected input",
            ));
        };
        let record_digest: [u8; 32] = Sha256::digest(&item.envelope).into();
        let updated = transaction.execute(
            "UPDATE agenturm_v4_observation_locators
             SET state='archive', block_id=?4, record_ordinal=?5, record_digest=?6
             WHERE source_key=?1 AND event_id=?2 COLLATE BINARY AND revision=?3
               AND state='hot' AND history_sequence=?7 AND event_digest=?8
               AND session_id IS ?9 AND operation_id IS ?10
               AND observed_at_unix_ns=?11 AND worker_id IS ?12 AND turn_id IS ?13
               AND block_id IS NULL AND record_ordinal IS NULL AND record_digest IS NULL",
            params![
                item.candidate.source_key,
                item.candidate.event_id,
                i64::from(item.candidate.revision),
                block_id,
                i64::try_from(*slot).map_err(|_| {
                    HistoryCompactionError::InvalidStoredState("D02 slot exceeds SQLite range")
                })?,
                record_digest.as_slice(),
                i64::try_from(item.candidate.history_sequence).map_err(|_| {
                    HistoryCompactionError::InvalidStoredState(
                        "history sequence exceeds SQLite range",
                    )
                })?,
                item.candidate.event_digest.as_slice(),
                item.candidate.session_id,
                item.candidate.operation_id,
                i64::try_from(item.candidate.observed_at_unix_ns).map_err(|_| {
                    HistoryCompactionError::InvalidStoredState(
                        "observation time exceeds SQLite range",
                    )
                })?,
                item.candidate.worker_id,
                item.candidate.turn_id,
            ],
        )?;
        if updated != 1 {
            return Err(HistoryCompactionError::StaleCandidate);
        }
    }
    hook(Phase::LocatorUpdate);
    #[cfg(test)]
    {
        maybe_fault(Phase::LocatorUpdate)?;
        test_faults::pause_if_requested(Phase::LocatorUpdate, &transaction);
    }

    for assignment in &archived.assignments {
        let item = selected.get(assignment.input_index).ok_or(
            HistoryCompactionError::InvalidStoredState(
                "D02 assignment is outside the selected input",
            ),
        )?;
        let deleted = transaction.execute(
            "DELETE FROM agenturm_observations
             WHERE source_key=?1 AND event_id=?2 COLLATE BINARY AND revision=?3
               AND history_sequence=?4 AND event_digest=?5 AND scope=?6
               AND session_key IS ?7 AND worker_id IS ?8 AND turn_id IS ?9
               AND operation_id IS ?10 AND observed_at_unix_ns=?11
               AND kind_code=?12 AND state_code IS ?13 AND kind_json=?14 COLLATE BINARY",
            params![
                item.candidate.source_key,
                item.candidate.event_id,
                i64::from(item.candidate.revision),
                i64::try_from(item.candidate.history_sequence).map_err(|_| {
                    HistoryCompactionError::InvalidStoredState(
                        "history sequence exceeds SQLite range",
                    )
                })?,
                item.candidate.event_digest.as_slice(),
                item.candidate.scope,
                item.candidate.session_key,
                item.candidate.worker_id,
                item.candidate.turn_id,
                item.candidate.operation_id,
                i64::try_from(item.candidate.observed_at_unix_ns).map_err(|_| {
                    HistoryCompactionError::InvalidStoredState(
                        "observation time exceeds SQLite range",
                    )
                })?,
                item.candidate.kind_code,
                item.candidate.state_code,
                item.candidate.kind_json,
            ],
        )?;
        if deleted != 1 {
            return Err(HistoryCompactionError::StaleCandidate);
        }
    }
    hook(Phase::HotDelete);
    #[cfg(test)]
    {
        maybe_fault(Phase::HotDelete)?;
        test_faults::pause_if_requested(Phase::HotDelete, &transaction);
    }

    let archived_count = archived.assignments.len();
    let oversized_count = archived.report.oversized.len();
    hook(Phase::Commit);
    #[cfg(test)]
    maybe_fault(Phase::Commit)?;
    transaction.commit()?;
    #[cfg(test)]
    {
        maybe_fault_after_commit(Phase::Commit)?;
        test_faults::pause_if_requested(Phase::Commit, connection);
    }

    Ok(HistoryCompactionOutcome {
        selected_records: selected_count,
        archived_records: archived_count,
        oversized_records: oversized_count,
        committed: true,
        snapshot: fence.snapshot,
    })
}

fn make_envelope(
    header: &CandidateHeader,
    payload: &str,
) -> Result<EvidenceEnvelopeV4, HistoryCompactionError> {
    Ok(EvidenceEnvelopeV4 {
        history_sequence: header.history_sequence,
        observed_at_unix_ns: header.observed_at_unix_ns,
        event_id: header.event_id.clone(),
        revision: header.revision,
        event_digest: header.event_digest,
        worker_id: header.worker_id.clone(),
        turn_id: header.turn_id.clone(),
        operation_id: header.operation_id.clone(),
        payload: payload.as_bytes().to_vec(),
    })
}

fn current_unix_time_ns() -> Result<u64, HistoryCompactionError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
        .ok_or(HistoryCompactionError::InvalidRequest(
            "system clock is outside the supported range",
        ))
}

fn source_key_for(
    connection: &Connection,
    grant: &HistoryCompactionGrant,
) -> Result<i64, HistoryCompactionError> {
    connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys
             WHERE source_id=?1",
            [grant.source_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(HistoryCompactionError::GrantChanged)
}

fn session_key_for(
    connection: &Connection,
    source_key: i64,
    session_id: Option<&str>,
) -> Result<Option<i64>, HistoryCompactionError> {
    session_id
        .map(|session_id| {
            connection
                .query_row(
                    "SELECT session_key FROM agenturm_v2_session_keys
                     WHERE source_key=?1 AND session_id=?2",
                    params![source_key, session_id.as_bytes()],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(HistoryCompactionError::GrantChanged)
        })
        .transpose()
}

fn verify_grant(
    connection: &Connection,
    grant: &HistoryCompactionGrant,
) -> Result<(), HistoryCompactionError> {
    let stored: Option<(Vec<u8>, i64, Vec<u8>, i64)> = connection
        .query_row(
            "SELECT source_fingerprint, epoch, nonce, enabled
             FROM agenturm_content_grants
             WHERE source_id=?1 AND kind=?2",
            params![grant.source_id, grant.target.grant_kind()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if stored
        .as_ref()
        .is_some_and(|(fingerprint, epoch, nonce, enabled)| {
            fingerprint.as_slice() == grant.source_fingerprint
                && *epoch == grant.epoch
                && nonce.as_slice() == grant.nonce
                && *enabled == 1
        })
    {
        Ok(())
    } else {
        Err(HistoryCompactionError::GrantChanged)
    }
}

fn read_snapshot_fence(
    connection: &Connection,
    requested: Option<&CompactionSnapshot>,
) -> Result<SnapshotFence, HistoryCompactionError> {
    let (cutoff, offset, minimum): (i64, i64, i64) = connection.query_row(
        "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
         FROM agenturm_retention_state WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if cutoff < 0 || offset < 0 || minimum < offset {
        return Err(HistoryCompactionError::InvalidStoredState(
            "retention barrier fields are outside their bounds",
        ));
    }
    let incarnation: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='read_incarnation'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let incarnation = incarnation.ok_or(HistoryCompactionError::InvalidStoredState(
        "history read incarnation is missing",
    ))?;
    if incarnation.len() != 32 || !incarnation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(HistoryCompactionError::InvalidStoredState(
            "history read incarnation is invalid",
        ));
    }
    let head = receipt_head(connection)?;
    let newest = head
        .checked_add(offset)
        .ok_or(HistoryCompactionError::InvalidStoredState(
            "history snapshot watermark is exhausted",
        ))?;
    let snapshot_id = if let Some(requested) = requested {
        if requested.incarnation != incarnation {
            return Err(HistoryCompactionError::SnapshotExpired);
        }
        i64::try_from(requested.snapshot_id).map_err(|_| HistoryCompactionError::SnapshotExpired)?
    } else {
        newest
    };
    if snapshot_id < minimum || snapshot_id > newest {
        return Err(HistoryCompactionError::SnapshotExpired);
    }
    let watermark = snapshot_id
        .checked_sub(offset)
        .ok_or(HistoryCompactionError::SnapshotExpired)?;
    Ok(SnapshotFence {
        snapshot: CompactionSnapshot {
            snapshot_id: u64::try_from(snapshot_id)
                .map_err(|_| HistoryCompactionError::SnapshotExpired)?,
            incarnation,
        },
        watermark,
        minimum_snapshot_id: minimum,
        snapshot_offset: offset,
        retention_cutoff_unix_ns: cutoff,
    })
}

fn receipt_head(connection: &Connection) -> Result<i64, HistoryCompactionError> {
    let history: i64 = connection.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
        [],
        |row| row.get(0),
    )?;
    let eval_exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
         WHERE type='table' AND name='agenturm_eval_detail_admissions')",
        [],
        |row| row.get(0),
    )?;
    let eval = if eval_exists {
        connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_eval_detail_admissions",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let head = history.max(eval);
    if head < 0 {
        return Err(HistoryCompactionError::InvalidStoredState(
            "history receipt head is negative",
        ));
    }
    Ok(head)
}

fn revalidate_snapshot_fence(
    connection: &Connection,
    expected: &SnapshotFence,
) -> Result<(), HistoryCompactionError> {
    let current = read_snapshot_fence(connection, Some(&expected.snapshot))?;
    if current.snapshot.incarnation != expected.snapshot.incarnation
        || current.snapshot_id() != expected.snapshot.snapshot_id
        || current.minimum_snapshot_id != expected.minimum_snapshot_id
        || current.snapshot_offset != expected.snapshot_offset
        || current.retention_cutoff_unix_ns != expected.retention_cutoff_unix_ns
        || current.watermark != expected.watermark
    {
        return Err(HistoryCompactionError::SnapshotExpired);
    }
    Ok(())
}

impl SnapshotFence {
    fn snapshot_id(&self) -> u64 {
        self.snapshot.snapshot_id
    }
}

/// Resolves only the paired kind code from an internally typed archive target.
fn observation_kind_for_grant(
    grant: &HistoryCompactionGrant,
) -> Result<i64, HistoryCompactionError> {
    let kind_code = grant.target.observation_kind_code();
    crate::v2_kind::kind_spec(kind_code)
        .map(|_| kind_code)
        .map_err(|_| {
            HistoryCompactionError::InvalidRequest(
                "content grant kind has no exact observation-kind mapping",
            )
        })
}

fn select_headers(
    connection: &Connection,
    source_key: i64,
    session_key: Option<i64>,
    kind_code: i64,
    cold_before_unix_ns: i64,
    watermark: i64,
) -> Result<Vec<CandidateHeader>, HistoryCompactionError> {
    // The active-lifecycle guard only depends on the requested exact owner, not
    // on any candidate row. Evaluate it once using the sparse lifecycle index
    // instead of rescanning every source observation for each candidate.
    let active_owner_exists: bool = if session_key.is_some() {
        connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_observations AS active
                   INDEXED BY agenturm_session_facts_by_kind
                 WHERE active.source_key=?1 AND active.session_key=?2
                   AND active.kind_code IN (9, 19) AND active.kind_code=9
                   AND active.state_code IN (1, 5)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_v4_observation_locators AS active_newer
                       WHERE active_newer.source_key=active.source_key
                         AND active_newer.event_id=active.event_id COLLATE BINARY
                         AND active_newer.revision > active.revision
                   )
             )",
            params![source_key, session_key],
            |row| row.get(0),
        )?
    } else {
        connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_observations AS active
                   INDEXED BY agenturm_observations_by_source_time
                 WHERE active.source_key=?1 AND active.session_key IS NULL
                   AND active.kind_code=9 AND active.state_code IN (1, 5)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_v4_observation_locators AS active_newer
                       WHERE active_newer.source_key=active.source_key
                         AND active_newer.event_id=active.event_id COLLATE BINARY
                         AND active_newer.revision > active.revision
                   )
             )",
            params![source_key],
            |row| row.get(0),
        )?
    };
    if active_owner_exists {
        return Ok(Vec::new());
    }

    // Session owners use the narrow session index instead of scanning the
    // source-time index for every batch. Source owners have no session rows to
    // narrow and retain the source-time index.
    let sql = if session_key.is_some() {
        "SELECT o.source_key, o.session_key, o.scope,
                CAST(session.session_id AS TEXT),
                o.event_id, o.revision, o.history_sequence, o.event_digest,
                o.operation_id, o.observed_at_unix_ns, o.worker_id, o.turn_id,
                o.kind_code, o.state_code, length(CAST(o.kind_json AS BLOB)),
                l.session_id, l.history_sequence, l.event_digest, l.operation_id,
                l.observed_at_unix_ns, l.worker_id, l.turn_id,
                l.block_id, l.record_ordinal, l.record_digest
         FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
         JOIN agenturm_v4_observation_locators AS l
           ON l.source_key=o.source_key AND l.event_id=o.event_id COLLATE BINARY
          AND l.revision=o.revision
         LEFT JOIN agenturm_v2_session_keys AS session
           ON session.source_key=o.source_key AND session.session_key=o.session_key
         WHERE o.session_key=?2 AND o.source_key=?1
           AND o.observed_at_unix_ns <= ?3 AND o.history_sequence <= ?4
           AND o.kind_code=?5
           AND o.kind_json IS NOT NULL
           AND length(CAST(o.kind_json AS BLOB)) BETWEEN 1 AND ?6
           AND l.state='hot'
           AND l.block_id IS NULL AND l.record_ordinal IS NULL AND l.record_digest IS NULL
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_v4_observation_locators AS newer
               WHERE newer.source_key=o.source_key
                 AND newer.event_id=o.event_id COLLATE BINARY
                 AND newer.revision > o.revision
           )
         ORDER BY o.history_sequence, o.event_id COLLATE BINARY, o.revision
         LIMIT ?7"
    } else {
        "SELECT o.source_key, o.session_key, o.scope,
                CAST(session.session_id AS TEXT),
                o.event_id, o.revision, o.history_sequence, o.event_digest,
                o.operation_id, o.observed_at_unix_ns, o.worker_id, o.turn_id,
                o.kind_code, o.state_code, length(CAST(o.kind_json AS BLOB)),
                l.session_id, l.history_sequence, l.event_digest, l.operation_id,
                l.observed_at_unix_ns, l.worker_id, l.turn_id,
                l.block_id, l.record_ordinal, l.record_digest
         FROM agenturm_observations AS o
         JOIN agenturm_v4_observation_locators AS l
           ON l.source_key=o.source_key AND l.event_id=o.event_id COLLATE BINARY
          AND l.revision=o.revision
         LEFT JOIN agenturm_v2_session_keys AS session
           ON session.source_key=o.source_key AND session.session_key=o.session_key
         WHERE o.source_key=?1 AND o.session_key IS NULL
           AND o.observed_at_unix_ns <= ?3 AND o.history_sequence <= ?4
           AND o.kind_code=?5
           AND o.kind_json IS NOT NULL
           AND length(CAST(o.kind_json AS BLOB)) BETWEEN 1 AND ?6
           AND l.state='hot'
           AND l.block_id IS NULL AND l.record_ordinal IS NULL AND l.record_digest IS NULL
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_v4_observation_locators AS newer
               WHERE newer.source_key=o.source_key
                 AND newer.event_id=o.event_id COLLATE BINARY
                 AND newer.revision > o.revision
           )
         ORDER BY o.history_sequence, o.event_id COLLATE BINARY, o.revision
         LIMIT ?7"
    };
    let mut statement = connection.prepare(sql)?;
    let raw = statement
        .query_map(
            params![
                source_key,
                session_key,
                cold_before_unix_ns,
                watermark,
                kind_code,
                i64::try_from(MAX_COMPACTION_PAYLOAD_BYTES).expect("constant fits SQLite"),
                i64::try_from(MAX_SELECTION_HEADERS).expect("constant fits SQLite"),
            ],
            raw_candidate_header,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut headers = Vec::with_capacity(raw.len());
    for raw in raw {
        let header = decode_candidate_header(raw)?;
        if header.source_key != source_key || header.session_key != session_key {
            return Err(HistoryCompactionError::InvalidStoredState(
                "candidate escaped the requested exact owner",
            ));
        }
        if header.scope
            != if session_key.is_some() {
                "session"
            } else {
                "source"
            }
        {
            return Err(HistoryCompactionError::InvalidStoredState(
                "candidate scope does not match its session key",
            ));
        }
        if header.kind_json_bytes == 0 {
            continue;
        }
        // The locator is an immutable exact revision marker while hot.
        let candidate_matches_locator: bool = connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_v4_observation_locators AS locator
                 JOIN agenturm_observations AS observation
                   ON observation.source_key=locator.source_key
                  AND observation.event_id=locator.event_id COLLATE BINARY
                  AND observation.revision=locator.revision
                 WHERE locator.source_key=?1 AND locator.event_id=?2 COLLATE BINARY
                   AND locator.revision=?3 AND locator.state='hot'
                   AND locator.session_id IS ?4
                   AND locator.history_sequence=observation.history_sequence
                   AND locator.event_digest=observation.event_digest
                   AND locator.operation_id IS observation.operation_id
                   AND locator.observed_at_unix_ns=observation.observed_at_unix_ns
                   AND locator.worker_id IS observation.worker_id
                   AND locator.turn_id IS observation.turn_id
             )",
            params![
                header.source_key,
                header.event_id,
                i64::from(header.revision),
                header.session_id
            ],
            |row| row.get(0),
        )?;
        if !candidate_matches_locator {
            return Err(HistoryCompactionError::InvalidStoredState(
                "hot locator does not exactly match its observation",
            ));
        }
        headers.push(header);
    }
    Ok(headers)
}

#[allow(clippy::type_complexity)]
fn raw_candidate_header(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(
    i64,
    Option<i64>,
    String,
    Option<String>,
    String,
    i64,
    i64,
    Vec<u8>,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    i64,
    Option<i64>,
    i64,
    Option<String>,
    i64,
    Vec<u8>,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<Vec<u8>>,
)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
        row.get(17)?,
        row.get(18)?,
        row.get(19)?,
        row.get(20)?,
        row.get(21)?,
        row.get(22)?,
        row.get(23)?,
        row.get(24)?,
    ))
}

#[allow(clippy::type_complexity)]
fn decode_candidate_header(
    raw: (
        i64,
        Option<i64>,
        String,
        Option<String>,
        String,
        i64,
        i64,
        Vec<u8>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        i64,
        Option<i64>,
        i64,
        Option<String>,
        i64,
        Vec<u8>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<Vec<u8>>,
    ),
) -> Result<CandidateHeader, HistoryCompactionError> {
    let (
        source_key,
        session_key,
        scope,
        session_id,
        event_id,
        revision,
        history_sequence,
        event_digest,
        operation_id,
        observed_at,
        worker_id,
        turn_id,
        kind_code,
        state_code,
        kind_json_bytes,
        locator_session,
        locator_sequence,
        locator_digest,
        locator_operation,
        locator_observed_at,
        locator_worker,
        locator_turn,
        locator_block_id,
        locator_ordinal,
        locator_record_digest,
    ) = raw;
    let revision = u32::try_from(revision).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate revision is out of range")
    })?;
    let history_sequence = u64::try_from(history_sequence).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate history sequence is invalid")
    })?;
    let observed_at_unix_ns = u64::try_from(observed_at).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate timestamp is invalid")
    })?;
    let event_digest: [u8; 32] = event_digest.try_into().map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate event digest is not 32 bytes")
    })?;
    let kind_json_bytes = usize::try_from(kind_json_bytes).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate kind payload length is invalid")
    })?;
    if source_key <= 0
        || history_sequence == 0
        || locator_session != session_id
        || u64::try_from(locator_sequence).ok() != Some(history_sequence)
        || locator_digest.as_slice() != event_digest
        || locator_operation != operation_id
        || u64::try_from(locator_observed_at).ok() != Some(observed_at_unix_ns)
        || locator_worker != worker_id
        || locator_turn != turn_id
        || locator_block_id.is_some()
        || locator_ordinal.is_some()
        || locator_record_digest.is_some()
    {
        return Err(HistoryCompactionError::InvalidStoredState(
            "candidate locator does not match its exact hot observation",
        ));
    }
    Ok(CandidateHeader {
        source_key,
        session_key,
        scope,
        session_id,
        event_id,
        revision,
        history_sequence,
        event_digest,
        operation_id,
        observed_at_unix_ns,
        worker_id,
        turn_id,
        kind_code,
        state_code,
        kind_json_bytes,
    })
}

fn read_candidate_kind_json(
    connection: &Connection,
    header: &CandidateHeader,
) -> Result<String, HistoryCompactionError> {
    let payload: String = connection.query_row(
        "SELECT kind_json FROM agenturm_observations
         WHERE source_key=?1 AND event_id=?2 COLLATE BINARY AND revision=?3",
        params![
            header.source_key,
            header.event_id,
            i64::from(header.revision)
        ],
        |row| row.get(0),
    )?;
    if payload.len() != header.kind_json_bytes {
        return Err(HistoryCompactionError::StaleCandidate);
    }
    Ok(payload)
}

#[allow(clippy::type_complexity)]
fn read_exact_candidate(
    connection: &Connection,
    source_key: i64,
    session_key: Option<i64>,
    event_id: &str,
    revision: u32,
    expected_kind_code: i64,
) -> Result<Option<Candidate>, HistoryCompactionError> {
    let raw: Option<(
        Option<i64>,
        String,
        Option<String>,
        i64,
        Vec<u8>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        i64,
        Option<i64>,
        i64,
        String,
        Option<String>,
        i64,
        Vec<u8>,
        Option<String>,
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<Vec<u8>>,
    )> = connection
        .query_row(
            "SELECT o.session_key, o.scope, CAST(session.session_id AS TEXT),
                    o.history_sequence, o.event_digest, o.operation_id,
                    o.observed_at_unix_ns, o.worker_id, o.turn_id, o.kind_code,
                    o.state_code, length(CAST(o.kind_json AS BLOB)), o.kind_json,
                    l.session_id, l.history_sequence, l.event_digest,
                    l.operation_id, l.observed_at_unix_ns, l.worker_id, l.turn_id,
                    l.block_id, l.record_ordinal, l.record_digest
             FROM agenturm_observations AS o
             JOIN agenturm_v4_observation_locators AS l
               ON l.source_key=o.source_key AND l.event_id=o.event_id COLLATE BINARY
              AND l.revision=o.revision
             LEFT JOIN agenturm_v2_session_keys AS session
               ON session.source_key=o.source_key AND session.session_key=o.session_key
             WHERE o.source_key=?1 AND o.session_key IS ?2
               AND o.event_id=?3 COLLATE BINARY AND o.revision=?4
               AND l.state='hot' AND o.kind_code=?5",
            params![
                source_key,
                session_key,
                event_id,
                i64::from(revision),
                expected_kind_code,
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                    row.get(16)?,
                    row.get(17)?,
                    row.get(18)?,
                    row.get(19)?,
                    row.get(20)?,
                    row.get(21)?,
                    row.get(22)?,
                ))
            },
        )
        .optional()?;
    let Some((
        stored_session_key,
        scope,
        session_id,
        history_sequence,
        event_digest,
        operation_id,
        observed_at,
        worker_id,
        turn_id,
        kind_code,
        state_code,
        kind_json_len,
        kind_json,
        locator_session,
        locator_sequence,
        locator_digest,
        locator_operation,
        locator_observed_at,
        locator_worker,
        locator_turn,
        locator_block_id,
        locator_ordinal,
        locator_record_digest,
    )) = raw
    else {
        return Ok(None);
    };
    let event_digest: [u8; 32] = event_digest.try_into().map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate event digest is not 32 bytes")
    })?;
    let history_sequence = u64::try_from(history_sequence).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate history sequence is invalid")
    })?;
    let observed_at_unix_ns = u64::try_from(observed_at).map_err(|_| {
        HistoryCompactionError::InvalidStoredState("candidate timestamp is invalid")
    })?;
    if stored_session_key != session_key
        || locator_session != session_id
        || u64::try_from(locator_sequence).ok() != Some(history_sequence)
        || locator_digest.as_slice() != event_digest
        || locator_operation != operation_id
        || u64::try_from(locator_observed_at).ok() != Some(observed_at_unix_ns)
        || locator_worker != worker_id
        || locator_turn != turn_id
        || locator_block_id.is_some()
        || locator_ordinal.is_some()
        || locator_record_digest.is_some()
        || usize::try_from(kind_json_len).ok() != Some(kind_json.len())
    {
        return Err(HistoryCompactionError::StaleCandidate);
    }
    Ok(Some(Candidate {
        source_key,
        session_key,
        scope,
        session_id,
        event_id: event_id.to_owned(),
        revision,
        history_sequence,
        event_digest,
        operation_id,
        observed_at_unix_ns,
        worker_id,
        turn_id,
        kind_code,
        state_code,
        kind_json,
    }))
}

fn is_still_eligible(
    connection: &Connection,
    candidate: &Candidate,
    expected_kind_code: i64,
    cutoff: i64,
    watermark: i64,
    pins: &std::collections::BTreeSet<PinnedRevision>,
) -> Result<bool, HistoryCompactionError> {
    if candidate.kind_code != expected_kind_code
        || pins.contains(&PinnedRevision {
            event_id: candidate.event_id.clone(),
            revision: candidate.revision,
        })
        || i64::try_from(candidate.observed_at_unix_ns)
            .ok()
            .is_none_or(|time| time > cutoff)
        || i64::try_from(candidate.history_sequence)
            .ok()
            .is_none_or(|sequence| sequence > watermark)
    {
        return Ok(false);
    }
    let has_newer: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_v4_observation_locators
             WHERE source_key=?1 AND event_id=?2 COLLATE BINARY AND revision>?3
         )",
        params![
            candidate.source_key,
            candidate.event_id,
            i64::from(candidate.revision)
        ],
        |row| row.get(0),
    )?;
    if has_newer {
        return Ok(false);
    }
    let in_flight: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_observations AS active
             WHERE active.source_key=?1 AND active.session_key IS ?2
               AND active.kind_code=9 AND active.state_code IN (1, 5)
               AND NOT EXISTS (
                   SELECT 1 FROM agenturm_v4_observation_locators AS active_newer
                   WHERE active_newer.source_key=active.source_key
                     AND active_newer.event_id=active.event_id COLLATE BINARY
                     AND active_newer.revision > active.revision
               )
         )",
        params![candidate.source_key, candidate.session_key],
        |row| row.get(0),
    )?;
    Ok(!in_flight)
}

#[cfg(test)]
fn maybe_fault(phase: Phase) -> Result<(), HistoryCompactionError> {
    test_faults::fail(phase)
}

#[cfg(test)]
fn maybe_fault_after_commit(phase: Phase) -> Result<(), HistoryCompactionError> {
    test_faults::fail_after_commit(phase)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FaultPoint {
    #[default]
    None,
    AfterSelection,
    AfterEncoding,
    AfterBlockInsert,
    AfterLocatorUpdate,
    AfterHotDelete,
    AfterCommit,
}

#[cfg(test)]
pub(crate) mod test_faults {
    use super::{FaultPoint, HistoryCompactionError, Phase};
    use rusqlite::Connection;
    use std::cell::{Cell, RefCell};
    use std::io::Write;
    use std::net::TcpStream;

    thread_local! {
        static POINT: Cell<FaultPoint> = const { Cell::new(FaultPoint::None) };
        static PAUSE: RefCell<Option<(FaultPoint, String)>> = const { RefCell::new(None) };
    }

    pub(crate) struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            POINT.with(|point| point.set(FaultPoint::None));
        }
    }

    pub(crate) fn install(point: FaultPoint) -> Guard {
        POINT.with(|current| current.set(point));
        Guard
    }

    pub(crate) struct PauseGuard;

    impl Drop for PauseGuard {
        fn drop(&mut self) {
            PAUSE.with(|pause| *pause.borrow_mut() = None);
        }
    }

    pub(crate) fn pause_at(point: FaultPoint, address: String) -> PauseGuard {
        PAUSE.with(|pause| *pause.borrow_mut() = Some((point, address)));
        PauseGuard
    }

    fn current() -> FaultPoint {
        POINT.with(Cell::get)
    }

    pub(super) fn pause_if_requested(phase: Phase, connection: &Connection) {
        let Some((point, address)) = PAUSE.with(|pause| pause.borrow().clone()) else {
            return;
        };
        let matches = match phase {
            Phase::Selection => point == FaultPoint::AfterSelection,
            Phase::Encoding => point == FaultPoint::AfterEncoding,
            Phase::BlockInsert => point == FaultPoint::AfterBlockInsert,
            Phase::LocatorUpdate => point == FaultPoint::AfterLocatorUpdate,
            Phase::HotDelete => point == FaultPoint::AfterHotDelete,
            Phase::Commit => point == FaultPoint::AfterCommit,
        };
        if !matches {
            return;
        }

        assert_eq!(
            connection.is_autocommit(),
            phase == Phase::Commit,
            "precommit crash checkpoints must be inside the write transaction"
        );
        let label = match phase {
            Phase::Selection => "selection",
            Phase::Encoding => "encoding",
            Phase::BlockInsert => "block-insert",
            Phase::LocatorUpdate => "locator-update",
            Phase::HotDelete => "hot-delete",
            Phase::Commit => "postcommit",
        };
        let mut stream =
            TcpStream::connect(address).expect("connect D04 child to crash-test barrier");
        writeln!(stream, "{label}").expect("send D04 crash-test phase");
        stream.flush().expect("flush D04 crash-test phase");
        // The parent deliberately kills this process while it is parked. Keep
        // the connection open so the parent has an unambiguous checkpoint.
        // `park` may wake spuriously, so re-park forever: only external
        // termination ends this checkpoint.
        loop {
            std::thread::park();
        }
    }

    pub(super) fn fail(phase: Phase) -> Result<(), HistoryCompactionError> {
        let point = match phase {
            Phase::Selection => FaultPoint::AfterSelection,
            Phase::Encoding => FaultPoint::AfterEncoding,
            Phase::BlockInsert => FaultPoint::AfterBlockInsert,
            Phase::LocatorUpdate => FaultPoint::AfterLocatorUpdate,
            Phase::HotDelete => FaultPoint::AfterHotDelete,
            Phase::Commit => return Ok(()),
        };
        if current() == point {
            Err(HistoryCompactionError::InjectedFailure)
        } else {
            Ok(())
        }
    }

    pub(super) fn fail_after_commit(phase: Phase) -> Result<(), HistoryCompactionError> {
        if phase == Phase::Commit && current() == FaultPoint::AfterCommit {
            Err(HistoryCompactionError::InjectedFailure)
        } else {
            Ok(())
        }
    }
}
