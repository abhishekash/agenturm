//! Compact Storage V2 projection readers (C09): usage, metric, trace/link,
//! evaluation, MCP, permission, work-log and grant-gated evidence projections.
//!
//! # Candidate-only status and integration obligations
//!
//! This module is a crate-private candidate implementation over the compact
//! C02/C03/C05/C06 schema. It is not wired into `Store` public dispatch or
//! schema-36 candidate validation in this change, and it never enables V2
//! automatically. The orchestrator must register `v2_projections` at the
//! crate root (this module includes its usage, metric and evaluation readers),
//! install the non-observation projection auxiliary tables with
//! [`install_projection_schema`], and dispatch the matching public
//! projection/evidence methods only after explicit candidate activation.
//!
//! Every reader resolves and fences its compact snapshot once, authorizes and
//! applies projection/content-grant predicates before limiting pages, reverses
//! dictionary identities, decodes stable kind/state codes with byte caps, and
//! keeps exact totals, unknown-vs-zero, revision and retention semantics
//! aligned with the V1 public contracts.

#![allow(dead_code)]
#![allow(clippy::too_many_arguments)]

#[path = "v2_projection_eval.rs"]
mod v2_projection_eval;
#[path = "v2_projection_metric.rs"]
mod v2_projection_metric;
#[path = "v2_projection_usage.rs"]
mod v2_projection_usage;

use crate::content_grant::{
    CodexOperationEvidence, CodexOperationSelection, ContentGrantScope, ContentKind, MetadataGrant,
    MetadataGrantScope, UserTextEvidence,
};
use crate::eval_detail::{
    EvalDetailRecord, EvalDetailSelection, EvalFindingSelection, EvalResultDetail,
};
use crate::eval_inventory::EvalInventoryQuery;
use crate::eval_outcome::{
    EvalImportReport, EvalOutcome, EvalPage, EvalQuery, RetainedEvalOutcome, SelectedEvalPage,
    SelectedEvalQuery,
};
use crate::linked_trace::{
    McpTraceQuery, ResolvedTraceReview, ResolvedTraceTurn, StandaloneTraceQuery, TraceReviewQuery,
    TraceTurnQuery,
};
use crate::metric_history::MetricHistoryQuery;
use crate::usage_history::UsageHistoryQuery;
use crate::v2_admission::{self, AdmissionError};
use crate::v2_identity;
use crate::v2_indexes;
use crate::v2_kind;
use crate::{
    MAX_EVENT_ID_BYTES, MAX_SESSION_KEY_BYTES, MAX_SOURCE_ID_BYTES, Result, StoreError,
    validate_identifier,
};
use agenturm_kernel::retained_history::{
    FindingProjection, HistoryProjection, MetricHistoryPage, UsageHistoryPage,
};
use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation as KernelObservation,
    ObservationIdentity as KernelObservationIdentity, ObservationKind as KernelObservationKind,
    ObservationPage, ObservationPosition, ObservationQuery,
    ObservationScope as KernelObservationScope, ReadSnapshot,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap};

/// Maximum serialized observation kind payload bytes accepted per row.
pub(super) const MAX_KIND_JSON_BYTES: usize = crate::v2_history::MAX_KIND_JSON_BYTES;
/// Linked-trace turn resolution retained scope budget, matching V1.
const MAX_TRACE_SCOPE_ROWS: usize = 4096;
const EVENT_ID_MAX_BYTES: usize = MAX_EVENT_ID_BYTES;

/// Read-work counters observable by crate tests and future qualification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProjectionReadWork {
    pub(crate) source_pages: usize,
    pub(crate) source_lookups: usize,
    pub(crate) source_metadata_rows: usize,
    pub(crate) session_lookups: usize,
    pub(crate) head_seeks: usize,
    pub(crate) next_seeks: usize,
    pub(crate) selection_rows_fetched: usize,
    pub(crate) decoded_rows: usize,
    pub(crate) returned_rows: usize,
    pub(crate) peak_open_streams: usize,
}

/// One compact port of an approved content grant binding. Public V1
/// `ContentGrant` keeps its fields private; orchestrator wiring can bridge this
/// crate-private token to the public type at the store boundary.
#[derive(Clone)]
pub struct ProjectionContentGrant {
    scope: ContentGrantScope,
    epoch: i64,
    nonce: [u8; 16],
}

impl std::fmt::Debug for ProjectionContentGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompactContentGrant")
            .field("scope", &self.scope)
            .field("epoch", &self.epoch)
            .field("nonce", &"[REDACTED]")
            .finish()
    }
}

impl ProjectionContentGrant {
    pub fn scope(&self) -> &ContentGrantScope {
        &self.scope
    }

    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    pub fn binding_fingerprint(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(b"agenturm-content-approval/1");
        hash.update(self.scope.source_fingerprint());
        hash.update(self.epoch.to_be_bytes());
        hash.update(self.nonce);
        hash.finalize().into()
    }
}

/// Installs non-observation projection auxiliary tables unavailable in the
/// standalone C05 compact schema (evaluation outcomes/details and content
/// grants) without changing the C05/C06 observation schema or indexes.
pub(crate) fn install_projection_schema(connection: &Connection) -> Result<()> {
    v2_projection_eval::install_projection_schema(connection)
}

// ---------------------------------------------------------------------------
// Shared compact snapshot, identity and decoding helpers
// ---------------------------------------------------------------------------

pub(super) fn map_admission_error(error: AdmissionError) -> StoreError {
    match error {
        AdmissionError::Invalid(message) => StoreError::Invalid(message),
        AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        AdmissionError::SnapshotReplaced => StoreError::SnapshotReplaced,
        AdmissionError::Sqlite(error) => StoreError::Sqlite(error),
        AdmissionError::Serialization(error) => StoreError::Serialization(error),
        AdmissionError::CorruptState(message) => StoreError::Invalid(message),
        _ => StoreError::Invalid("compact history read failed"),
    }
}

pub(super) fn with_read_fence<T>(
    connection: &Connection,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    if connection.is_autocommit() {
        let transaction = connection.unchecked_transaction()?;
        let value = read(&transaction)?;
        transaction.commit()?;
        Ok(value)
    } else {
        read(connection)
    }
}

pub(super) fn resolve_snapshot(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64)> {
    v2_admission::resolve_compact_snapshot(connection, requested).map_err(map_admission_error)
}

pub(super) fn read_retention_cutoff(connection: &Connection) -> Result<u64> {
    let cutoff: i64 = connection
        .query_row(
            "SELECT cutoff_unix_ns FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(StoreError::Invalid("retention state is not initialized"))?;
    u64::try_from(cutoff).map_err(|_| StoreError::Invalid("retention cutoff is invalid"))
}

pub(super) fn lookup_source_record(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<(i64, Vec<u8>)>> {
    Ok(connection
        .query_row(
            "SELECT source_key, source_id FROM agenturm_v2_source_keys WHERE source_id = ?1",
            params![source_id.as_bytes()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?)
}

pub(super) fn lookup_source_key(connection: &Connection, source_id: &str) -> Result<Option<i64>> {
    Ok(lookup_source_record(connection, source_id)?.map(|(key, _)| key))
}

pub(super) fn lookup_session_key(
    connection: &Connection,
    source_key: i64,
    session_id: &str,
) -> Result<Option<i64>> {
    Ok(connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key, session_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn decode_stored_source(bytes: Vec<u8>) -> Result<String> {
    let source_id =
        String::from_utf8(bytes).map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    v2_identity::validate_source_id(&source_id)
        .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    Ok(source_id)
}

pub(super) fn decode_stored_session(bytes: Vec<u8>) -> Result<String> {
    let session_id = String::from_utf8(bytes)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
    v2_identity::validate_session_id(&session_id)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
    Ok(session_id)
}

pub(super) fn source_id_for_key(connection: &Connection, source_key: i64) -> Result<String> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key = ?1",
            params![source_key],
            |row| row.get(0),
        )
        .optional()?;
    decode_stored_source(bytes.ok_or(StoreError::Invalid("stored source ID is invalid"))?)
}

pub(super) fn session_id_for_key(
    connection: &Connection,
    source_key: i64,
    session_key: i64,
) -> Result<String> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT session_id FROM agenturm_v2_session_keys
             WHERE session_key = ?1 AND source_key = ?2",
            params![session_key, source_key],
            |row| row.get(0),
        )
        .optional()?;
    decode_stored_session(bytes.ok_or(StoreError::Invalid("stored session ID is invalid"))?)
}

pub(super) fn decode_observation_kind(
    kind_code: i64,
    state_code: Option<i64>,
    kind_json: &str,
) -> Result<KernelObservationKind> {
    v2_kind::decode_kind_fields(kind_code, state_code, kind_json)
        .map_err(|_| StoreError::Invalid("stored observation kind is invalid"))
}

pub(super) fn read_source_dictionary_page(
    connection: &Connection,
    boundary: Option<&[u8]>,
    work: &mut ProjectionReadWork,
) -> Result<Vec<(i64, Vec<u8>)>> {
    work.source_pages += 1;
    let limit = i64::try_from(v2_indexes::SOURCE_METADATA_PAGE_ROWS)
        .map_err(|_| StoreError::Invalid("source metadata page limit is invalid"))?;
    let rows = if let Some(boundary) = boundary {
        let mut statement = connection.prepare(v2_indexes::SOURCE_DICTIONARY_PAGE_SQL)?;
        let rows = statement.query_map(params![boundary, limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut statement = connection.prepare(v2_indexes::SOURCE_DICTIONARY_FIRST_PAGE_SQL)?;
        let rows = statement.query_map(params![limit], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    work.source_metadata_rows += rows.len();
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Compact projected / linked / plain history pages
// ---------------------------------------------------------------------------

enum HistoryMode<'a> {
    Projection(&'a HistoryProjection),
    Findings {
        projection: FindingProjection,
        locator_ledger: bool,
    },
    Linked {
        native_source_id: &'a str,
        operation: Option<&'a str>,
    },
    Unlinked,
}

#[derive(Clone)]
struct SourceStream {
    source_key: i64,
    source_id: String,
    session_key: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SelectedKey {
    source_key: i64,
    source_id: String,
    event_id: String,
    revision: u32,
    observed_at_unix_ns: u64,
}

#[derive(Clone)]
struct LinkedAnchor {
    source_key: i64,
    session_key: i64,
    native_source_id: String,
}

struct SelectionResult {
    rows: Vec<SelectedKey>,
    has_more: bool,
}

impl SelectionResult {
    fn empty() -> Self {
        Self {
            rows: Vec::new(),
            has_more: false,
        }
    }
}

#[derive(Clone, Copy)]
enum CursorFilter<'a> {
    None,
    Before(&'a ObservationPosition),
    Tuple {
        observed_at: i64,
        event_id: &'a str,
        revision: i64,
    },
}

struct MergeItem {
    key: SelectedKey,
    stream_index: usize,
}

impl Ord for MergeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .observed_at_unix_ns
            .cmp(&other.key.observed_at_unix_ns)
            .then_with(|| {
                self.key
                    .source_id
                    .as_bytes()
                    .cmp(other.key.source_id.as_bytes())
            })
            .then_with(|| {
                self.key
                    .event_id
                    .as_bytes()
                    .cmp(other.key.event_id.as_bytes())
            })
            .then_with(|| self.key.revision.cmp(&other.key.revision))
            .then_with(|| self.stream_index.cmp(&other.stream_index))
    }
}

impl PartialOrd for MergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for MergeItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for MergeItem {}

fn valid_trace_id(value: &str) -> bool {
    crate::linked_trace::valid_trace_id(value)
}

fn validate_projection(query: &ObservationQuery, projection: &HistoryProjection) -> Result<()> {
    match projection {
        HistoryProjection::Traces { trace_id: Some(id) }
        | HistoryProjection::Progress { trace_id: Some(id) } => {
            if !valid_trace_id(id)
                || !query
                    .harness_id
                    .as_deref()
                    .is_some_and(|source| source.starts_with("otlp."))
            {
                return Err(StoreError::Invalid(
                    "exact trace history requires a telemetry source and trace",
                ));
            }
        }
        HistoryProjection::Mcp { query: Some(term) }
            if !HistoryProjection::valid_mcp_query(term) =>
        {
            return Err(StoreError::Invalid("invalid MCP history search term"));
        }
        _ => {}
    }
    Ok(())
}

fn validate_plain_query(
    query: &ObservationQuery,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
) -> Result<()> {
    if query.limit == 0 || query.limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(StoreError::Invalid("observation page limit is invalid"));
    }
    if let Some(source_id) = &query.harness_id {
        validate_identifier(source_id, MAX_SOURCE_ID_BYTES, "harness ID")?;
        ExtensionId::parse(source_id.clone()).map_err(|_| StoreError::Invalid("harness ID"))?;
    }
    if let Some(session_id) = &query.session_id {
        validate_identifier(session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
    }
    if let Some(turn_id) = turn_id {
        if query.harness_id.is_none() || query.session_id.is_none() {
            return Err(StoreError::Invalid(
                "turn history requires a source and session",
            ));
        }
        validate_identifier(turn_id, MAX_SESSION_KEY_BYTES, "turn ID")?;
    }
    if let Some(Some(worker_id)) = worker_filter {
        validate_identifier(worker_id, MAX_SESSION_KEY_BYTES, "worker ID")?;
    }
    if let Some(before) = &query.before {
        validate_identifier(&before.harness_id, MAX_SOURCE_ID_BYTES, "harness ID")?;
        ExtensionId::parse(before.harness_id.clone())
            .map_err(|_| StoreError::Invalid("harness ID"))?;
        validate_identifier(&before.event_id, EVENT_ID_MAX_BYTES, "event ID")?;
        if before.observed_at_unix_ns > i64::MAX as u64 {
            return Err(StoreError::Invalid(
                "query timestamp exceeds SQLite INTEGER",
            ));
        }
        if query.snapshot_id != Some(before.snapshot_id) {
            return Err(StoreError::Invalid("query cursor snapshot does not match"));
        }
    }
    Ok(())
}

fn matches_projection(kind: &KernelObservationKind, projection: &HistoryProjection) -> bool {
    match (kind, projection) {
        (KernelObservationKind::HostSample(_), _) => false,
        (KernelObservationKind::PermissionDecision(_), HistoryProjection::Permissions) => true,
        (KernelObservationKind::NativeRequest(request), HistoryProjection::Permissions) => {
            request.request_kind == agenturm_kernel::native_review::NativeRequestKind::Approval
        }
        (
            KernelObservationKind::Lifecycle { .. }
            | KernelObservationKind::NativeRequest(_)
            | KernelObservationKind::PermissionDecision(_),
            HistoryProjection::RequestTransitions,
        ) => true,
        (
            KernelObservationKind::TraceSpanSummary(_) | KernelObservationKind::MetricDescriptor(_),
            HistoryProjection::Activity,
        ) => false,
        (_, HistoryProjection::Activity) => true,
        (KernelObservationKind::TraceSpan(span), HistoryProjection::Traces { trace_id }) => {
            trace_id.as_ref().is_none_or(|id| id == &span.trace_id)
        }
        (KernelObservationKind::SpanTokenUsage(usage), HistoryProjection::Traces { trace_id }) => {
            trace_id
                .as_ref()
                .is_none_or(|id| id == &usage.span.trace_id)
        }
        (
            KernelObservationKind::TraceProgress(progress),
            HistoryProjection::Traces { trace_id },
        ) => trace_id.as_ref().is_none_or(|id| id == &progress.trace_id),
        (
            KernelObservationKind::TraceProgress(progress),
            HistoryProjection::Progress { trace_id },
        ) => trace_id.as_ref().is_none_or(|id| id == &progress.trace_id),
        (
            KernelObservationKind::McpCall {
                server,
                tool,
                method,
                result,
                ..
            },
            HistoryProjection::Mcp { query },
        ) => query.as_ref().is_none_or(|query| {
            let folded = query.to_ascii_lowercase();
            [
                server.as_deref(),
                tool.as_deref(),
                Some(method.as_str()),
                Some(result.as_str()),
            ]
            .into_iter()
            .flatten()
            .any(|label| label.to_ascii_lowercase().contains(&folded))
        }),
        (
            KernelObservationKind::Usage { .. }
            | KernelObservationKind::CreditUsage { .. }
            | KernelObservationKind::ReportedCost(_)
            | KernelObservationKind::SpanTokenUsage(_),
            HistoryProjection::Usage,
        ) => true,
        (
            KernelObservationKind::Relationship { .. }
            | KernelObservationKind::WorkerSpawn(_)
            | KernelObservationKind::WorkerLaunch(_),
            HistoryProjection::Relationships,
        ) => true,
        (
            KernelObservationKind::Lifecycle { .. }
            | KernelObservationKind::Usage { .. }
            | KernelObservationKind::ReportedCost(_),
            HistoryProjection::WorkflowAlerts,
        ) => true,
        (_, HistoryProjection::WorkLog) => !matches!(
            kind,
            KernelObservationKind::Usage { .. }
                | KernelObservationKind::CreditUsage { .. }
                | KernelObservationKind::ReportedCost(_)
                | KernelObservationKind::SpanTokenUsage(_)
                | KernelObservationKind::MetricPoint(_)
                | KernelObservationKind::MetricDescriptor(_)
                | KernelObservationKind::HostSample(_)
                | KernelObservationKind::TraceSpan(_)
                | KernelObservationKind::TraceProgress(_)
                | KernelObservationKind::TraceSpanSummary(_)
                | KernelObservationKind::OtlpActivityLog(_)
                | KernelObservationKind::OtlpErrorLog(_)
                | KernelObservationKind::InternalReview(_)
                | KernelObservationKind::Relationship { .. }
        ),
        _ => false,
    }
}

fn require_projection_cursor(
    connection: &Connection,
    query: &ObservationQuery,
    mode: &HistoryMode<'_>,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    watermark: i64,
) -> Result<()> {
    const INVALID: StoreError =
        StoreError::Invalid("history cursor does not match the projected scope");
    let Some(position) = query.before.as_ref() else {
        return Ok(());
    };
    if matches!(mode, HistoryMode::Projection(_))
        && agenturm_kernel::is_host_source(&position.harness_id)
        || matches!(
            mode,
            HistoryMode::Projection(HistoryProjection::WorkflowAlerts)
        ) && position.harness_id.starts_with("otlp.")
        || query
            .harness_id
            .as_ref()
            .is_some_and(|id| id != &position.harness_id)
        || allowed_sources
            .is_some_and(|sources| !sources.iter().any(|id| id.as_str() == position.harness_id))
    {
        return Err(INVALID);
    }
    let Some(source_key) = lookup_source_key(connection, &position.harness_id)? else {
        return Err(INVALID);
    };
    let mut clauses = vec![
        "o.source_key = ?1".to_owned(),
        "o.event_id = ?2".to_owned(),
        "o.revision = ?3".to_owned(),
        "o.observed_at_unix_ns = ?4".to_owned(),
        "o.history_sequence <= ?5".to_owned(),
    ];
    let mut bindings = vec![
        Value::Integer(source_key),
        Value::Text(position.event_id.clone()),
        Value::Integer(i64::from(position.revision)),
        Value::Integer(
            i64::try_from(position.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("query timestamp exceeds SQLite INTEGER"))?,
        ),
        Value::Integer(watermark),
    ];
    if let Some(session_id) = query.session_id.as_deref() {
        let Some(session_key) = lookup_session_key(connection, source_key, session_id)? else {
            return Err(INVALID);
        };
        clauses.push(format!("o.session_key = ?{}", bindings.len() + 1));
        bindings.push(Value::Integer(session_key));
    }
    if let Some(turn_id) = turn_id {
        clauses.push(format!("o.turn_id = ?{}", bindings.len() + 1));
        bindings.push(Value::Text(turn_id.to_owned()));
    }
    match worker_filter {
        Some(Some(worker_id)) => {
            clauses.push(format!("o.worker_id = ?{}", bindings.len() + 1));
            bindings.push(Value::Text(worker_id.to_owned()));
        }
        Some(None) => clauses.push("o.worker_id IS NULL".into()),
        None => {}
    }
    if let HistoryMode::Findings {
        projection,
        locator_ledger,
    } = mode
    {
        let source = if *locator_ledger && matches!(projection, FindingProjection::Failures(_)) {
            // Neither the failure predicate nor the locator join uses source text.
            "NULL".to_owned()
        } else {
            bindings.push(Value::Text(position.harness_id.clone()));
            format!("?{}", bindings.len())
        };
        clauses.push(finding_filter(*projection, &source, "?5", *locator_ledger));
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM agenturm_observations AS o WHERE {})",
            clauses.join(" AND ")
        );
        if !connection.query_row(&sql, params_from_iter(bindings), |row| {
            row.get::<_, bool>(0)
        })? {
            return Err(INVALID);
        }
        return Ok(());
    }
    let HistoryMode::Projection(projection) = mode else {
        return Err(INVALID);
    };
    let correction_filter = match projection {
        HistoryProjection::WorkflowAlerts => Some(
            "o.scope = 'session' AND o.kind_code IN (9, 28, 20)
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations c
               WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                 AND c.revision > o.revision AND c.history_sequence <= ?5
             )
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations r
               WHERE r.source_id = ?{retired} AND r.event_id = o.event_id
                 AND r.revision > o.revision
             )",
        ),
        HistoryProjection::RequestTransitions => Some(
            "o.scope = 'session' AND o.kind_code IN (9, 14, 17)
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations c
               WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                 AND c.revision > o.revision AND c.history_sequence <= ?5
             )
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations r
               WHERE r.source_id = ?{retired} AND r.event_id = o.event_id
                 AND r.revision > o.revision
             )",
        ),
        HistoryProjection::Permissions => Some(
            "o.scope = 'session'
             AND (o.kind_code = 17 OR (o.kind_code = 14
                  AND json_extract(o.kind_json, '$.kind') = 'native_request'
                  AND json_extract(o.kind_json, '$.request_kind') = 'approval'))
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations c
               WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                 AND c.revision > o.revision AND c.history_sequence <= ?5
             )
             AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations r
               WHERE r.source_id = ?{retired} AND r.event_id = o.event_id
                 AND r.revision > o.revision
             )",
        ),
        HistoryProjection::WorkLog => {
            Some("o.kind_code NOT IN (28, 3, 20, 23, 13, 12, 7, 26, 25, 27, 15, 16, 8, 19)")
        }
        _ => None,
    };
    if let Some(filter) = correction_filter {
        let rendered = if filter.contains("{retired}") {
            bindings.push(Value::Text(position.harness_id.clone()));
            filter.replace("{retired}", &bindings.len().to_string())
        } else {
            filter.to_owned()
        };
        clauses.push(format!("({rendered})"));
    }
    let sql = format!(
        "SELECT o.kind_json, o.kind_code, o.state_code
         FROM agenturm_observations AS o
         WHERE {}",
        clauses.join(" AND ")
    );
    let mut statement = connection.prepare(&sql)?;
    let row = statement
        .query_row(params_from_iter(bindings.iter().cloned()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .optional()?
        .ok_or(INVALID)?;
    if row.0.len() > MAX_KIND_JSON_BYTES {
        return Err(INVALID);
    }
    let kind = decode_observation_kind(row.1, row.2, &row.0).map_err(|_| INVALID)?;
    if !matches_projection(&kind, projection) {
        return Err(INVALID);
    }
    Ok(())
}

fn finding_filter(
    projection: FindingProjection,
    source: &str,
    watermark: &str,
    locator_ledger: bool,
) -> String {
    let eligible = crate::history_projection::finding_predicate(projection, "o", source);
    if locator_ledger {
        // The locator's admission sequence survives retirement and archive
        // moves. The retired digest table may retain only the latest revision.
        return format!(
            "({eligible}) AND NOT EXISTS (
                SELECT 1 FROM agenturm_v4_observation_locators c
                WHERE c.source_key=o.source_key AND c.event_id=o.event_id
                  AND c.revision>o.revision AND c.history_sequence<={watermark}
            )",
        );
    }
    format!(
        "({eligible}) AND NOT EXISTS (
            SELECT 1 FROM agenturm_observations c
            WHERE c.source_key=o.source_key AND c.event_id=o.event_id
              AND c.revision>o.revision AND c.history_sequence<={watermark}
        ) AND NOT EXISTS (
            SELECT 1 FROM agenturm_retired_observations r
            WHERE r.source_id={source} AND r.event_id=o.event_id AND r.revision>o.revision
        )",
    )
}

fn build_stream_query(
    stream: &SourceStream,
    query: &ObservationQuery,
    mode: &HistoryMode<'_>,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    linked_anchor: Option<&LinkedAnchor>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    limit: usize,
) -> Result<(String, Vec<Value>)> {
    let mut clauses = Vec::<String>::new();
    let mut bindings = Vec::<Value>::new();
    let push_binding = |bindings: &mut Vec<Value>, value: Value| -> String {
        bindings.push(value);
        format!("?{}", bindings.len())
    };
    let source_placeholder = push_binding(&mut bindings, Value::Integer(stream.source_key));
    clauses.push(format!("o.source_key = {source_placeholder}"));
    let watermark_placeholder = push_binding(&mut bindings, Value::Integer(watermark));
    clauses.push(format!("o.history_sequence <= {watermark_placeholder}"));
    let linked = matches!(mode, HistoryMode::Linked { .. });
    if let Some(session_id) = query.session_id.as_deref() {
        match stream.session_key {
            Some(session_key) => {
                clauses.push(format!(
                    "o.session_key = {}",
                    push_binding(&mut bindings, Value::Integer(session_key))
                ));
            }
            None => {
                // No dictionary identity means no matching session-scoped row.
                let _ = session_id;
                clauses.push("0".into());
            }
        }
    }
    // Host sample exclusion for non-host-history reads.
    if stream.source_id.starts_with("host.") {
        clauses.push("o.kind_code <> 7".into());
    }
    match mode {
        HistoryMode::Findings {
            projection,
            locator_ledger,
        } => {
            let source = push_binding(&mut bindings, Value::Text(stream.source_id.clone()));
            clauses.push(finding_filter(
                *projection,
                &source,
                &watermark_placeholder,
                *locator_ledger,
            ));
        }
        HistoryMode::Projection(projection) => {
            let mut kind_clause = None;
            match projection {
                HistoryProjection::Activity => {
                    kind_clause = Some("o.kind_code NOT IN (27, 12)".to_owned());
                }
                HistoryProjection::Traces { trace_id } => {
                    kind_clause = Some("o.kind_code IN (26, 23, 25)".to_owned());
                    if let Some(trace_id) = trace_id {
                        let p1 = push_binding(&mut bindings, Value::Text(trace_id.clone()));
                        let p2 = push_binding(&mut bindings, Value::Text(trace_id.clone()));
                        let p3 = push_binding(&mut bindings, Value::Text(trace_id.clone()));
                        clauses.push(format!(
                            "((o.kind_code = 26 AND json_extract(o.kind_json, '$.trace_id') = {p1})
                               OR (o.kind_code = 23 AND json_extract(o.kind_json, '$.span.trace_id') = {p2})
                               OR (o.kind_code = 25 AND json_extract(o.kind_json, '$.trace_id') = {p3}))"
                        ));
                    }
                }
                HistoryProjection::Progress { trace_id } => {
                    kind_clause = Some("o.kind_code = 25".to_owned());
                    if let Some(trace_id) = trace_id {
                        clauses.push(format!(
                            "json_extract(o.kind_json, '$.trace_id') = {}",
                            push_binding(&mut bindings, Value::Text(trace_id.clone()))
                        ));
                    }
                }
                HistoryProjection::Mcp { query: term } => {
                    kind_clause = Some("o.kind_code = 10".to_owned());
                    if let Some(term) = term {
                        let p = push_binding(&mut bindings, Value::Text(term.clone()));
                        clauses.push(format!(
                            "(instr(lower(json_extract(o.kind_json, '$.server')), lower({p})) > 0
                              OR instr(lower(json_extract(o.kind_json, '$.tool')), lower({p})) > 0
                              OR instr(lower(json_extract(o.kind_json, '$.method')), lower({p})) > 0
                              OR instr(lower(json_extract(o.kind_json, '$.result')), lower({p})) > 0)"
                        ));
                    }
                }
                HistoryProjection::Usage => {
                    kind_clause = Some("o.kind_code IN (28, 3, 20, 23)".to_owned());
                }
                HistoryProjection::Relationships => {
                    kind_clause = Some("o.kind_code IN (19, 30, 29)".to_owned());
                }
                HistoryProjection::WorkflowAlerts => {
                    if stream.source_id.starts_with("otlp.") {
                        clauses.push("0".into());
                    } else {
                        let source_placeholder =
                            push_binding(&mut bindings, Value::Text(stream.source_id.clone()));
                        clauses.push(format!(
                            "o.scope = 'session' AND o.kind_code IN (9, 28, 20)
                             AND NOT EXISTS (SELECT 1 FROM agenturm_observations c
                               WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                                 AND c.revision > o.revision AND c.history_sequence <= {watermark_placeholder})
                             AND NOT EXISTS (SELECT 1 FROM agenturm_retired_observations r
                               WHERE r.source_id = {source_placeholder} AND r.event_id = o.event_id
                                 AND r.revision > o.revision)"
                        ));
                    }
                }
                HistoryProjection::RequestTransitions => {
                    let source_placeholder =
                        push_binding(&mut bindings, Value::Text(stream.source_id.clone()));
                    clauses.push(format!(
                        "o.scope = 'session' AND o.kind_code IN (9, 14, 17)
                         AND NOT EXISTS (SELECT 1 FROM agenturm_observations c
                           WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                             AND c.revision > o.revision AND c.history_sequence <= {watermark_placeholder})
                         AND NOT EXISTS (SELECT 1 FROM agenturm_retired_observations r
                           WHERE r.source_id = {source_placeholder} AND r.event_id = o.event_id
                             AND r.revision > o.revision)"
                    ));
                }
                HistoryProjection::Permissions => {
                    let source_placeholder =
                        push_binding(&mut bindings, Value::Text(stream.source_id.clone()));
                    clauses.push(format!(
                        "o.scope = 'session'
                         AND (o.kind_code = 17 OR (o.kind_code = 14
                              AND json_extract(o.kind_json, '$.kind') = 'native_request'
                              AND json_extract(o.kind_json, '$.request_kind') = 'approval'))
                         AND NOT EXISTS (SELECT 1 FROM agenturm_observations c
                           WHERE c.source_key = o.source_key AND c.event_id = o.event_id
                             AND c.revision > o.revision AND c.history_sequence <= {watermark_placeholder})
                         AND NOT EXISTS (SELECT 1 FROM agenturm_retired_observations r
                           WHERE r.source_id = {source_placeholder} AND r.event_id = o.event_id
                             AND r.revision > o.revision)"
                    ));
                }
                HistoryProjection::WorkLog => {
                    kind_clause = Some(
                        "o.kind_code NOT IN (28, 3, 20, 23, 13, 12, 7, 26, 25, 27, 15, 16, 8, 19)"
                            .to_owned(),
                    );
                }
            }
            if let Some(kind_clause) = kind_clause {
                clauses.push(kind_clause);
            }
        }
        HistoryMode::Linked {
            native_source_id,
            operation,
        } => {
            if !stream.source_id.starts_with("otlp.") {
                clauses.push("0".into());
            } else {
                clauses.push("o.kind_code IN (26, 25)".into());
                clauses.push(format!(
                    "json_extract(o.kind_json, '$.target_source_id') = {}",
                    push_binding(&mut bindings, Value::Text((*native_source_id).to_owned()))
                ));
                if let Some(anchor) = linked_anchor {
                    let anchor_source =
                        push_binding(&mut bindings, Value::Integer(anchor.source_key));
                    let anchor_session =
                        push_binding(&mut bindings, Value::Integer(anchor.session_key));
                    clauses.push(format!(
                        "EXISTS (SELECT 1 FROM agenturm_observations a
                          WHERE a.source_key = {anchor_source} AND a.session_key = {anchor_session}
                            AND a.scope = 'session' AND a.history_sequence <= {watermark_placeholder}
                            AND a.kind_code <> 26
                            AND (o.turn_id IS NULL OR (a.turn_id = o.turn_id
                                 AND a.worker_id IS o.worker_id)))"
                    ));
                } else {
                    clauses.push("0".into());
                }
                if let Some(operation) = operation {
                    clauses.push("o.scope = 'session' AND o.kind_code = 26".into());
                    clauses.push(format!(
                        "json_extract(o.kind_json, '$.target_operation_id') = {}",
                        push_binding(&mut bindings, Value::Text((*operation).to_owned()))
                    ));
                }
            }
        }
        HistoryMode::Unlinked => {}
    }
    if let Some(turn_id) = turn_id {
        clauses.push(format!(
            "o.turn_id = {}",
            push_binding(&mut bindings, Value::Text(turn_id.to_owned()))
        ));
    }
    match worker_filter {
        Some(Some(worker_id)) => {
            clauses.push(format!(
                "o.worker_id = {}",
                push_binding(&mut bindings, Value::Text(worker_id.to_owned()))
            ));
        }
        Some(None) => clauses.push("o.worker_id IS NULL".into()),
        None => {}
    }
    match cursor {
        CursorFilter::None => {}
        CursorFilter::Before(before) => {
            let cursor_time = i64::try_from(before.observed_at_unix_ns)
                .map_err(|_| StoreError::Invalid("query timestamp exceeds SQLite INTEGER"))?;
            match stream
                .source_id
                .as_bytes()
                .cmp(before.harness_id.as_bytes())
            {
                Ordering::Equal => {
                    let p1 = push_binding(&mut bindings, Value::Integer(cursor_time));
                    let p2 = push_binding(&mut bindings, Value::Text(before.event_id.clone()));
                    let p3 =
                        push_binding(&mut bindings, Value::Integer(i64::from(before.revision)));
                    clauses.push(format!(
                        "(o.observed_at_unix_ns, o.event_id, o.revision) < ({p1}, {p2}, {p3})"
                    ));
                }
                Ordering::Greater => {
                    clauses.push(format!(
                        "o.observed_at_unix_ns < {}",
                        push_binding(&mut bindings, Value::Integer(cursor_time))
                    ));
                }
                Ordering::Less => {
                    clauses.push(format!(
                        "o.observed_at_unix_ns <= {}",
                        push_binding(&mut bindings, Value::Integer(cursor_time))
                    ));
                }
            }
        }
        CursorFilter::Tuple {
            observed_at,
            event_id,
            revision,
        } => {
            let p1 = push_binding(&mut bindings, Value::Integer(observed_at));
            let p2 = push_binding(&mut bindings, Value::Text(event_id.to_owned()));
            let p3 = push_binding(&mut bindings, Value::Integer(revision));
            clauses.push(format!(
                "(o.observed_at_unix_ns, o.event_id, o.revision) < ({p1}, {p2}, {p3})"
            ));
        }
    }
    let limit = i64::try_from(limit)
        .map_err(|_| StoreError::Invalid("observation page limit is invalid"))?;
    let limit_placeholder = push_binding(&mut bindings, Value::Integer(limit));
    let forced_index = if stream.session_key.is_some()
        && query.harness_id.is_some()
        && query.session_id.is_some()
        && !linked
    {
        Some("agenturm_observations_by_session")
    } else {
        match mode {
            HistoryMode::Projection(HistoryProjection::Traces { .. })
            | HistoryMode::Projection(HistoryProjection::Progress { .. })
            | HistoryMode::Linked { .. } => {
                // Match the partial index predicate literally so SQLite can
                // prove the forced index is applicable.
                clauses.push("o.kind_code IN (23, 25, 26)".into());
                Some("agenturm_trace_observations_by_source_time")
            }
            HistoryMode::Projection(HistoryProjection::Mcp { .. }) => {
                Some("agenturm_mcp_observations_by_source_time")
            }
            _ => None,
        }
    };
    let index_clause = forced_index
        .map(|name| format!(" INDEXED BY {name}"))
        .unwrap_or_default();
    let sql = format!(
        "SELECT o.event_id, o.revision, o.observed_at_unix_ns
         FROM agenturm_observations AS o{index_clause}
         WHERE {}
         ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
         LIMIT {limit_placeholder}",
        clauses.join(" AND ")
    );
    Ok((sql, bindings))
}

fn query_stream_rows(
    connection: &Connection,
    stream: &SourceStream,
    query: &ObservationQuery,
    mode: &HistoryMode<'_>,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    linked_anchor: Option<&LinkedAnchor>,
    watermark: i64,
    cursor: CursorFilter<'_>,
    limit: usize,
) -> Result<Vec<SelectedKey>> {
    let (sql, bindings) = build_stream_query(
        stream,
        query,
        mode,
        turn_id,
        worker_filter,
        linked_anchor,
        watermark,
        cursor,
        limit,
    )?;
    let mut statement = connection.prepare_cached(&sql)?;
    let rows = statement.query_map(params_from_iter(bindings.iter().cloned()), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut selected = Vec::with_capacity(limit.min(1024));
    for row in rows {
        let (event_id, revision, observed_at) = row?;
        validate_identifier(&event_id, EVENT_ID_MAX_BYTES, "event ID")?;
        let revision = u32::try_from(revision)
            .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        selected.push(SelectedKey {
            source_key: stream.source_key,
            source_id: stream.source_id.clone(),
            event_id,
            revision,
            observed_at_unix_ns,
        });
    }
    Ok(selected)
}

fn collect_streams(
    connection: &Connection,
    query: &ObservationQuery,
    mode: &HistoryMode<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    work: &mut ProjectionReadWork,
) -> Result<(Vec<SourceStream>, Option<LinkedAnchor>)> {
    let mut streams = Vec::new();
    let linked_anchor = match mode {
        HistoryMode::Linked {
            native_source_id, ..
        } => {
            work.source_lookups += 1;
            let Some(native_key) = lookup_source_key(connection, native_source_id)? else {
                return Ok((Vec::new(), None));
            };
            let Some(session_id) = query.session_id.as_deref() else {
                return Ok((Vec::new(), None));
            };
            work.session_lookups += 1;
            let Some(session_key) = lookup_session_key(connection, native_key, session_id)? else {
                return Ok((Vec::new(), None));
            };
            Some(LinkedAnchor {
                source_key: native_key,
                session_key,
                native_source_id: native_source_id.to_string(),
            })
        }
        _ => None,
    };
    let linked = matches!(mode, HistoryMode::Linked { .. });
    let single_harness = if linked {
        None
    } else {
        query.harness_id.as_deref()
    };
    if let Some(harness_id) = single_harness {
        if allowed_sources
            .is_some_and(|allowed| !allowed.iter().any(|id| id.as_str() == harness_id))
        {
            return Ok((Vec::new(), linked_anchor));
        }
        work.source_lookups += 1;
        let Some((source_key, bytes)) = lookup_source_record(connection, harness_id)? else {
            return Ok((Vec::new(), linked_anchor));
        };
        work.source_metadata_rows += 1;
        if bytes != harness_id.as_bytes() {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        let stored = decode_stored_source(bytes)?;
        if stored != harness_id {
            return Err(StoreError::Invalid("stored source ID is invalid"));
        }
        if let Some(session_id) = query.session_id.as_deref() {
            work.session_lookups += 1;
            let Some(session_key) = lookup_session_key(connection, source_key, session_id)? else {
                return Ok((Vec::new(), linked_anchor));
            };
            streams.push(SourceStream {
                source_key,
                source_id: stored,
                session_key: Some(session_key),
            });
        } else {
            streams.push(SourceStream {
                source_key,
                source_id: stored,
                session_key: None,
            });
        }
        return Ok((streams, linked_anchor));
    }
    if let Some(allowed) = allowed_sources {
        let mut records = Vec::with_capacity(allowed.len());
        for source in allowed {
            work.source_lookups += 1;
            let Some((source_key, bytes)) = lookup_source_record(connection, source.as_str())?
            else {
                continue;
            };
            work.source_metadata_rows += 1;
            if bytes != source.as_str().as_bytes() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            let source_id = decode_stored_source(bytes)?;
            if source_id != source.as_str() {
                return Err(StoreError::Invalid("stored source ID is invalid"));
            }
            records.push((source_key, source_id));
        }
        records.sort_by(|left, right| right.1.as_bytes().cmp(left.1.as_bytes()));
        for (source_key, source_id) in records {
            let session_key = if let Some(session_id) = query.session_id.as_deref() {
                work.session_lookups += 1;
                match lookup_session_key(connection, source_key, session_id)? {
                    Some(key) => Some(key),
                    None => continue,
                }
            } else {
                None
            };
            if linked && !source_id.starts_with("otlp.") {
                continue;
            }
            streams.push(SourceStream {
                source_key,
                source_id,
                session_key,
            });
        }
    } else {
        let mut boundary: Option<Vec<u8>> = None;
        loop {
            let rows = read_source_dictionary_page(connection, boundary.as_deref(), work)?;
            if rows.is_empty() {
                break;
            }
            let count = rows.len();
            let last_boundary = rows.last().map(|(_, bytes)| bytes.clone());
            for (source_key, bytes) in rows {
                let source_id = decode_stored_source(bytes)?;
                if linked && !source_id.starts_with("otlp.") {
                    continue;
                }
                let session_key = if let Some(session_id) = query.session_id.as_deref() {
                    work.session_lookups += 1;
                    match lookup_session_key(connection, source_key, session_id)? {
                        Some(key) => Some(key),
                        None => continue,
                    }
                } else {
                    None
                };
                streams.push(SourceStream {
                    source_key,
                    source_id,
                    session_key,
                });
            }
            if count < v2_indexes::SOURCE_METADATA_PAGE_ROWS {
                break;
            }
            boundary = last_boundary;
        }
    }
    Ok((streams, linked_anchor))
}

struct MergeContext<'a> {
    connection: &'a Connection,
    query: &'a ObservationQuery,
    mode: &'a HistoryMode<'a>,
    turn_id: Option<&'a str>,
    worker_filter: Option<Option<&'a str>>,
    linked_anchor: Option<&'a LinkedAnchor>,
    watermark: i64,
    before: Option<&'a ObservationPosition>,
    work: ProjectionReadWork,
    streams: Vec<SourceStream>,
    heap: BinaryHeap<MergeItem>,
}

impl<'a> MergeContext<'a> {
    fn initialize_stream(&mut self, stream: SourceStream, stream_index: usize) -> Result<()> {
        let cursor = match self.before {
            Some(before) => CursorFilter::Before(before),
            None => CursorFilter::None,
        };
        self.work.head_seeks += 1;
        let rows = query_stream_rows(
            self.connection,
            &stream,
            self.query,
            self.mode,
            self.turn_id,
            self.worker_filter,
            self.linked_anchor,
            self.watermark,
            cursor,
            1,
        )?;
        self.work.selection_rows_fetched += rows.len();
        if let Some(key) = rows.into_iter().next() {
            self.streams.push(stream);
            debug_assert_eq!(self.streams.len() - 1, stream_index);
            self.heap.push(MergeItem { key, stream_index });
            self.work.peak_open_streams = self.work.peak_open_streams.max(self.heap.len());
        }
        Ok(())
    }

    fn advance_stream(&mut self, item: &MergeItem) -> Result<()> {
        let stream = self
            .streams
            .get(item.stream_index)
            .cloned()
            .ok_or(StoreError::Invalid(
                "compact history stream state is invalid",
            ))?;
        let observed_at = i64::try_from(item.key.observed_at_unix_ns)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        let cursor = CursorFilter::Tuple {
            observed_at,
            event_id: item.key.event_id.as_str(),
            revision: i64::from(item.key.revision),
        };
        self.work.next_seeks += 1;
        let rows = query_stream_rows(
            self.connection,
            &stream,
            self.query,
            self.mode,
            self.turn_id,
            self.worker_filter,
            self.linked_anchor,
            self.watermark,
            cursor,
            1,
        )?;
        self.work.selection_rows_fetched += rows.len();
        if let Some(key) = rows.into_iter().next() {
            self.heap.push(MergeItem {
                key,
                stream_index: item.stream_index,
            });
            self.work.peak_open_streams = self.work.peak_open_streams.max(self.heap.len());
        }
        Ok(())
    }

    fn merge_page(mut self, limit: usize) -> Result<(SelectionResult, ProjectionReadWork)> {
        let read_limit = limit
            .checked_add(1)
            .ok_or(StoreError::Invalid("observation page limit is invalid"))?;
        let mut newest_first = Vec::with_capacity(read_limit.min(self.heap.len()));
        while newest_first.len() < read_limit {
            let Some(item) = self.heap.pop() else {
                break;
            };
            if newest_first.len() + 1 < read_limit {
                self.advance_stream(&item)?;
            }
            newest_first.push(item.key);
        }
        let has_more = newest_first.len() > limit;
        newest_first.truncate(limit);
        newest_first.reverse();
        let work = self.work;
        Ok((
            SelectionResult {
                rows: newest_first,
                has_more,
            },
            work,
        ))
    }
}

fn select_page(
    connection: &Connection,
    query: &ObservationQuery,
    mode: &HistoryMode<'_>,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    watermark: i64,
) -> Result<(SelectionResult, ProjectionReadWork)> {
    let mut work = ProjectionReadWork::default();
    let (streams, linked_anchor) =
        collect_streams(connection, query, mode, allowed_sources, &mut work)?;
    if streams.is_empty() {
        return Ok((SelectionResult::empty(), work));
    }
    if let HistoryMode::Linked { .. } = mode
        && linked_anchor.is_none()
    {
        return Ok((SelectionResult::empty(), work));
    }
    let linked_anchor = linked_anchor.as_ref();
    let mut context = MergeContext {
        connection,
        query,
        mode,
        turn_id,
        worker_filter,
        linked_anchor,
        watermark,
        before: query.before.as_ref(),
        work,
        streams: Vec::new(),
        heap: BinaryHeap::new(),
    };
    let mut index = 0usize;
    for stream in streams {
        let had_rows = {
            let before_len = context.streams.len();
            context.initialize_stream(stream, index)?;
            context.streams.len() > before_len
        };
        if had_rows {
            index += 1;
        }
    }
    context.merge_page(query.limit)
}

struct RawHydratedRow {
    source_key: i64,
    source_bytes: Vec<u8>,
    scope: String,
    session_key: Option<i64>,
    session_bytes: Option<Vec<u8>>,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at: i64,
    kind_length: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
}

fn hydrate_page(
    connection: &Connection,
    watermark: i64,
    rows: &[SelectedKey],
    work: &mut ProjectionReadWork,
) -> Result<Vec<KernelObservation>> {
    let mut statement = connection.prepare(
        "SELECT o.source_key, s.source_id, o.scope, o.session_key, ss.session_id,
                o.worker_id, o.turn_id, o.operation_id, o.observed_at_unix_ns,
                length(CAST(o.kind_json AS BLOB)), o.kind_json, o.kind_code, o.state_code
         FROM agenturm_observations AS o
         JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.source_key = ?1 AND o.event_id = ?2 AND o.revision = ?3
           AND o.history_sequence <= ?4",
    )?;
    let mut observations = Vec::with_capacity(rows.len());
    for selected in rows {
        let mut result = statement.query(params![
            selected.source_key,
            selected.event_id,
            i64::from(selected.revision),
            watermark
        ])?;
        let Some(row) = result.next()? else {
            return Err(StoreError::Invalid("selected observation is missing"));
        };
        let raw = RawHydratedRow {
            source_key: row.get(0)?,
            source_bytes: row.get(1)?,
            scope: row.get(2)?,
            session_key: row.get(3)?,
            session_bytes: row.get(4)?,
            worker_id: row.get(5)?,
            turn_id: row.get(6)?,
            operation_id: row.get(7)?,
            observed_at: row.get(8)?,
            kind_length: row.get(9)?,
            kind_json: row.get(10)?,
            kind_code: row.get(11)?,
            state_code: row.get(12)?,
        };
        if raw.source_key != selected.source_key {
            return Err(StoreError::Invalid("stored observation source key changed"));
        }
        let source_id = decode_stored_source(raw.source_bytes)?;
        if source_id != selected.source_id {
            return Err(StoreError::Invalid(
                "stored observation source identity changed",
            ));
        }
        let observed_at_unix_ns = u64::try_from(raw.observed_at)
            .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
        if observed_at_unix_ns != selected.observed_at_unix_ns {
            return Err(StoreError::Invalid("stored observation timestamp changed"));
        }
        if raw.kind_length < 0 {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind_length = usize::try_from(raw.kind_length)
            .map_err(|_| StoreError::Invalid("stored observation kind length is invalid"))?;
        if kind_length > MAX_KIND_JSON_BYTES {
            return Err(StoreError::Invalid(
                "stored observation kind exceeds byte limit",
            ));
        }
        if raw.kind_json.len() != kind_length {
            return Err(StoreError::Invalid(
                "stored observation kind length is invalid",
            ));
        }
        let kind = decode_observation_kind(raw.kind_code, raw.state_code, &raw.kind_json)?;
        let session_id = match (raw.session_key, raw.session_bytes) {
            (None, None) => None,
            (Some(_), Some(bytes)) => Some(decode_stored_session(bytes)?),
            _ => {
                return Err(StoreError::Invalid(
                    "stored observation scope does not match session identity",
                ));
            }
        };
        let scope = match raw.scope.as_str() {
            "source" => {
                if session_id.is_some() {
                    return Err(StoreError::Invalid(
                        "stored observation scope does not match session identity",
                    ));
                }
                if raw.worker_id.is_some() || raw.turn_id.is_some() || raw.operation_id.is_some() {
                    return Err(StoreError::Invalid("stored observation scope is invalid"));
                }
                KernelObservationScope::Source
            }
            "session" => {
                if session_id.is_none() {
                    return Err(StoreError::Invalid(
                        "stored observation scope does not match session identity",
                    ));
                }
                KernelObservationScope::Session
            }
            _ => return Err(StoreError::Invalid("unknown observation scope")),
        };
        let harness_id = ExtensionId::parse(source_id)
            .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
        work.decoded_rows += 1;
        observations.push(KernelObservation {
            harness_id,
            event_id: selected.event_id.clone(),
            revision: selected.revision,
            identity: KernelObservationIdentity {
                scope,
                session_id,
                worker_id: raw.worker_id,
                turn_id: raw.turn_id,
                operation_id: raw.operation_id,
            },
            observed_at_unix_ns,
            kind,
        });
    }
    Ok(observations)
}

fn query_history_core(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    mode: HistoryMode<'_>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<(ObservationPage, ProjectionReadWork)> {
    match &mode {
        HistoryMode::Projection(projection) => {
            validate_projection(query, projection)?;
            validate_plain_query(query, turn_id, worker_filter)?;
        }
        _ => validate_plain_query(query, turn_id, worker_filter)?,
    }
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) = resolve_snapshot(connection, query.snapshot_id)?;
        if matches!(
            mode,
            HistoryMode::Projection(_) | HistoryMode::Findings { .. }
        ) {
            require_projection_cursor(
                connection,
                query,
                &mode,
                turn_id,
                worker_filter,
                allowed_sources,
                watermark,
            )?;
        }
        let (selection, mut work) = select_page(
            connection,
            query,
            &mode,
            turn_id,
            worker_filter,
            allowed_sources,
            watermark,
        )?;
        work.returned_rows = selection.rows.len();
        let observations = hydrate_page(connection, watermark, &selection.rows, &mut work)?;
        Ok((
            ObservationPage {
                observations,
                has_more: selection.has_more,
                snapshot_id,
            },
            work,
        ))
    })
}

pub(crate) fn query_retained_findings(
    connection: &Connection,
    query: &ObservationQuery,
    projection: FindingProjection,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
) -> Result<ObservationPage> {
    with_read_fence(connection, |connection| {
        let locator_ledger =
            v2_admission::table_exists_in(connection, "agenturm_v4_observation_locators")
                .map_err(map_admission_error)?;
        query_history_core(
            connection,
            query,
            turn_id,
            worker_filter,
            HistoryMode::Findings {
                projection,
                locator_ledger,
            },
            None,
        )
        .map(|(page, _)| page)
    })
}

// ---------------------------------------------------------------------------
// Public-for-the-crate projection entry points
// ---------------------------------------------------------------------------

pub(crate) fn query_projected_history(
    connection: &Connection,
    query: &ObservationQuery,
    projection: &HistoryProjection,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    query_projected_history_with_work(
        connection,
        query,
        projection,
        turn_id,
        worker_filter,
        allowed_sources,
    )
    .map(|(page, _)| page)
}

pub(crate) fn query_projected_history_with_work(
    connection: &Connection,
    query: &ObservationQuery,
    projection: &HistoryProjection,
    turn_id: Option<&str>,
    worker_filter: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<(ObservationPage, ProjectionReadWork)> {
    validate_projection(query, projection)?;
    if worker_filter.is_some() && turn_id.is_none() {
        return Err(StoreError::Invalid("worker history requires a native turn"));
    }
    query_history_core(
        connection,
        query,
        turn_id,
        worker_filter,
        HistoryMode::Projection(projection),
        allowed_sources,
    )
}

pub(crate) fn query_linked_traces(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    query_linked_traces_impl(connection, query, None, None, allowed_sources)
}

pub(crate) fn query_linked_traces_from_sources(
    connection: &Connection,
    query: &ObservationQuery,
    allowed_sources: &BTreeSet<ExtensionId>,
) -> Result<ObservationPage> {
    query_linked_traces_impl(connection, query, None, None, Some(allowed_sources))
}

pub(crate) fn query_linked_turn_traces(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
    worker_id: Option<&str>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    query_linked_traces_impl(
        connection,
        query,
        Some(turn_id),
        Some(worker_id),
        allowed_sources,
    )
}

pub(crate) fn query_linked_turn_traces_from_sources(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: &str,
    worker_id: Option<&str>,
    allowed_sources: &BTreeSet<ExtensionId>,
) -> Result<ObservationPage> {
    query_linked_traces_impl(
        connection,
        query,
        Some(turn_id),
        Some(worker_id),
        Some(allowed_sources),
    )
}

fn query_linked_traces_impl(
    connection: &Connection,
    query: &ObservationQuery,
    turn_id: Option<&str>,
    worker_id: Option<Option<&str>>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    if query
        .harness_id
        .as_deref()
        .is_none_or(|source| source.starts_with("otlp."))
        || query.session_id.is_none()
    {
        return Err(StoreError::Invalid(
            "linked traces require a harness source and session",
        ));
    }
    let native_source_id = query
        .harness_id
        .as_deref()
        .expect("linked trace harness is present");
    query_history_core(
        connection,
        query,
        turn_id,
        worker_id,
        HistoryMode::Linked {
            native_source_id,
            operation: None,
        },
        allowed_sources,
    )
    .map(|(page, _)| page)
}

// ---------------------------------------------------------------------------
// Standalone traces, MCP trace pages and trace turn resolution
// ---------------------------------------------------------------------------

pub(crate) fn query_standalone_trace(
    connection: &Connection,
    query: &StandaloneTraceQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<ObservationPage> {
    if allowed_sources.is_some_and(|allowed| !allowed.contains(&query.source_id)) {
        return Err(StoreError::Invalid("trace source is unavailable"));
    }
    if !query.source_id.as_str().starts_with("otlp.")
        || !valid_trace_id(&query.trace_id)
        || !(1..=MAX_DURABLE_SNAPSHOT_OBSERVATIONS).contains(&query.limit)
    {
        return Err(StoreError::Invalid(
            "standalone trace review scope is invalid",
        ));
    }
    validate_identifier(&query.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
    if let Some(worker) = &query.worker_id {
        validate_identifier(worker, MAX_SESSION_KEY_BYTES, "worker ID")?;
    }
    if let Some(cursor) = &query.before {
        validate_identifier(&cursor.event_id, EVENT_ID_MAX_BYTES, "trace event ID")?;
        if cursor.harness_id != query.source_id.as_str()
            || query.snapshot_id != Some(cursor.snapshot_id)
            || cursor.observed_at_unix_ns > i64::MAX as u64
        {
            return Err(StoreError::Invalid(
                "trace cursor does not match the review scope",
            ));
        }
    }
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) = resolve_snapshot(connection, query.snapshot_id)?;
        let Some(source_key) = lookup_source_key(connection, query.source_id.as_str())? else {
            if query.before.is_some() {
                return Err(StoreError::Invalid(
                    "trace cursor occurrence is outside the review scope",
                ));
            }
            return Ok(ObservationPage {
                observations: Vec::new(),
                snapshot_id,
                has_more: false,
            });
        };
        let Some(session_key) = lookup_session_key(connection, source_key, &query.session_id)?
        else {
            if query.before.is_some() {
                return Err(StoreError::Invalid(
                    "trace cursor occurrence is outside the review scope",
                ));
            }
            return Ok(ObservationPage {
                observations: Vec::new(),
                snapshot_id,
                has_more: false,
            });
        };
        let prefix = format!("otlp:{}:", query.trace_id);
        let prefix_end = format!("{prefix}~");
        let before = query.before.as_ref();
        let scan_limit = i64::try_from(MAX_TRACE_SCOPE_ROWS + 1)
            .map_err(|_| StoreError::Invalid("trace scope budget is invalid"))?;
        let page_limit = i64::try_from(query.limit + 1)
            .map_err(|_| StoreError::Invalid("observation page limit is invalid"))?;
        let sql = "WITH spans AS MATERIALIZED (
                SELECT o.event_id, o.revision, o.worker_id, o.turn_id, o.observed_at_unix_ns,
                       json_extract(o.kind_json, '$.span_id') AS span_id
                FROM agenturm_observations AS o
                WHERE o.source_key = :source
                  AND o.event_id >= :prefix AND o.event_id < :prefix_end
                  AND o.scope = 'session' AND o.session_key = :session
                  AND o.operation_id IS NULL
                  AND (:worker IS NULL OR o.worker_id = :worker)
                  AND o.history_sequence <= :watermark
                  AND o.kind_code = 26
                  AND json_extract(o.kind_json, '$.kind') = 'trace_span'
                  AND json_extract(o.kind_json, '$.trace_id') = :trace
                  AND o.event_id = :prefix || json_extract(o.kind_json, '$.span_id')
                LIMIT :scan_limit
            ), bounds AS (
                SELECT count(*) AS span_count FROM spans
            ), candidates AS MATERIALIZED (
                SELECT event_id, revision, worker_id, turn_id, observed_at_unix_ns FROM spans
                WHERE (SELECT span_count FROM bounds) < :scan_limit
                UNION ALL
                SELECT companion.event_id, companion.revision, companion.worker_id,
                       companion.turn_id, companion.observed_at_unix_ns
                FROM spans
                CROSS JOIN agenturm_observations AS companion
                  ON companion.source_key = :source AND companion.revision = spans.revision
                 AND companion.event_id IN (spans.event_id || ':summary',
                     'otlp-usage:' || :trace || ':' || spans.span_id,
                     'otlp-cost:' || :trace || ':' || spans.span_id)
                WHERE (SELECT span_count FROM bounds) < :scan_limit
                  AND companion.scope = 'session' AND companion.session_key = :session
                  AND companion.worker_id IS spans.worker_id
                  AND companion.turn_id IS spans.turn_id
                  AND companion.operation_id IS NULL
                  AND companion.observed_at_unix_ns = spans.observed_at_unix_ns
                  AND companion.history_sequence <= :watermark
                  AND (
                    (companion.event_id = spans.event_id || ':summary'
                      AND companion.kind_code = 27
                      AND json_extract(companion.kind_json, '$.kind') = 'trace_span_summary'
                      AND json_extract(companion.kind_json, '$.trace_id') = :trace
                      AND json_extract(companion.kind_json, '$.span_id') = spans.span_id)
                    OR (companion.event_id = 'otlp-usage:' || :trace || ':' || spans.span_id
                      AND companion.kind_code = 23
                      AND json_extract(companion.kind_json, '$.kind') = 'span_token_usage'
                      AND json_extract(companion.kind_json, '$.span.trace_id') = :trace
                      AND json_extract(companion.kind_json, '$.span.span_id') = spans.span_id)
                    OR (companion.event_id = 'otlp-cost:' || :trace || ':' || spans.span_id
                      AND companion.kind_code = 20
                      AND json_extract(companion.kind_json, '$.kind') = 'reported_cost'
                      AND json_extract(companion.kind_json, '$.span.trace_id') = :trace
                      AND json_extract(companion.kind_json, '$.span.span_id') = spans.span_id)
                  )
            ), page AS (
                SELECT event_id, revision, worker_id, turn_id, observed_at_unix_ns
                FROM candidates
                WHERE :before_time IS NULL
                   OR (observed_at_unix_ns, event_id, revision) < (:before_time, :before_event, :before_revision)
                ORDER BY observed_at_unix_ns DESC, event_id DESC, revision DESC
                LIMIT :limit
            )
            SELECT bounds.span_count,
              (:before_time IS NULL OR EXISTS (
                 SELECT 1 FROM candidates AS anchor
                 WHERE anchor.observed_at_unix_ns = :before_time
                   AND anchor.event_id = :before_event AND anchor.revision = :before_revision
              )), page.event_id, page.revision, page.worker_id, page.turn_id,
              page.observed_at_unix_ns
            FROM bounds LEFT JOIN page ON true
            ORDER BY page.observed_at_unix_ns DESC, page.event_id DESC, page.revision DESC";
        let mut statement = connection.prepare(sql)?;
        let mut results = statement.query(rusqlite::named_params! {
            ":source": source_key,
            ":session": session_key,
            ":worker": query.worker_id,
            ":trace": query.trace_id,
            ":prefix": prefix,
            ":prefix_end": prefix_end,
            ":watermark": watermark,
            ":scan_limit": scan_limit,
            ":limit": page_limit,
            ":before_time": before.map(|item| item.observed_at_unix_ns as i64),
            ":before_event": before.map(|item| item.event_id.as_str()),
            ":before_revision": before.map(|item| item.revision),
        })?;
        let mut keys = Vec::new();
        let mut cursor_checked = false;
        while let Some(row) = results.next()? {
            let count: i64 = row.get(0)?;
            let span_count = usize::try_from(count)
                .map_err(|_| StoreError::Invalid("trace scope count is invalid"))?;
            if span_count > MAX_TRACE_SCOPE_ROWS {
                return Err(StoreError::TraceScopeTooLarge {
                    max_rows: MAX_TRACE_SCOPE_ROWS,
                });
            }
            let cursor_exists: bool = row.get(1)?;
            if !cursor_checked {
                cursor_checked = true;
                if !cursor_exists {
                    return Err(StoreError::Invalid(
                        "trace cursor occurrence is outside the review scope",
                    ));
                }
            }
            let Some(event_id) = row.get::<_, Option<String>>(2)? else {
                continue;
            };
            let revision: i64 = row.get(3)?;
            let revision = u32::try_from(revision)
                .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
            let observed_at: i64 = row.get(6)?;
            let observed_at_unix_ns = u64::try_from(observed_at)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
            validate_identifier(&event_id, EVENT_ID_MAX_BYTES, "trace event ID")?;
            keys.push(SelectedKey {
                source_key,
                source_id: query.source_id.as_str().to_owned(),
                event_id,
                revision,
                observed_at_unix_ns,
            });
        }
        let has_more = keys.len() > query.limit;
        keys.truncate(query.limit);
        keys.reverse();
        let mut work = ProjectionReadWork::default();
        let observations = hydrate_page(connection, watermark, &keys, &mut work)?;
        // Standalone trace rows always carry the queried session identity.
        for observation in &observations {
            if observation.identity.session_id.as_deref() != Some(query.session_id.as_str())
                || observation.identity.operation_id.is_some()
            {
                return Err(StoreError::Invalid(
                    "stored trace observation scope is invalid",
                ));
            }
        }
        Ok(ObservationPage {
            observations,
            snapshot_id,
            has_more,
        })
    })
}

type RawMcpAnchor = (Option<i64>, Option<Vec<u8>>, String, Option<String>, String);

pub(crate) fn query_mcp_traces(
    connection: &Connection,
    query: &McpTraceQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<Option<ObservationPage>> {
    validate_identifier(
        query.source_id.as_str(),
        MAX_SOURCE_ID_BYTES,
        "MCP source ID",
    )?;
    validate_identifier(&query.event_id, MAX_EVENT_ID_BYTES, "MCP event ID")?;
    if query.source_id.as_str().starts_with("otlp.")
        || allowed_sources.is_some_and(|sources| !sources.contains(&query.source_id))
    {
        return Ok(None);
    }
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) = resolve_snapshot(connection, Some(query.snapshot_id))?;
        let Some(source_key) = lookup_source_key(connection, query.source_id.as_str())? else {
            return Ok(None);
        };
        let anchor: Option<RawMcpAnchor> = connection
            .query_row(
                "SELECT o.session_key, ss.session_id, o.turn_id, o.worker_id, o.operation_id
                 FROM agenturm_observations AS o
                 LEFT JOIN agenturm_v2_session_keys AS ss
                   ON ss.session_key = o.session_key AND ss.source_key = o.source_key
                 WHERE o.source_key = ?1 AND o.event_id = ?2 AND o.revision = ?3
                   AND o.scope = 'session' AND o.session_key IS NOT NULL
                   AND o.turn_id IS NOT NULL AND o.operation_id IS NOT NULL
                   AND o.kind_code = 10
                   AND json_extract(o.kind_json, '$.kind') = 'mcp_call'
                   AND o.history_sequence <= ?4",
                params![
                    source_key,
                    query.event_id,
                    i64::from(query.revision),
                    watermark
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((session_key, session_bytes, turn_id, worker_id, operation_id)) = anchor else {
            return Ok(None);
        };
        let session_key = session_key.ok_or(StoreError::Invalid(
            "MCP call anchor is missing session identity",
        ))?;
        let session_bytes = session_bytes.ok_or(StoreError::Invalid(
            "MCP call anchor is missing session identity",
        ))?;
        let session_id = decode_stored_session(session_bytes)?;
        if lookup_session_key(connection, source_key, &session_id)? != Some(session_key) {
            return Err(StoreError::Invalid("MCP call session identity is invalid"));
        }
        validate_identifier(&operation_id, MAX_SESSION_KEY_BYTES, "MCP operation ID")?;
        let page_query = ObservationQuery {
            limit: query.limit,
            harness_id: Some(query.source_id.as_str().to_owned()),
            session_id: Some(session_id),
            before: query.before.clone(),
            snapshot_id: Some(snapshot_id),
        };
        let (page, _) = query_history_core(
            connection,
            &page_query,
            Some(&turn_id),
            Some(worker_id.as_deref()),
            HistoryMode::Linked {
                native_source_id: query.source_id.as_str(),
                operation: Some(&operation_id),
            },
            allowed_sources,
        )?;
        Ok(Some(page))
    })
}

fn resolve_trace_turn_in(
    connection: &Connection,
    query: &TraceTurnQuery,
) -> Result<Option<ResolvedTraceTurn>> {
    validate_identifier(&query.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
    validate_identifier(&query.harness_id, MAX_SOURCE_ID_BYTES, "native source ID")?;
    validate_identifier(
        &query.trace_source_id,
        MAX_SOURCE_ID_BYTES,
        "trace source ID",
    )?;
    if query.harness_id.starts_with("otlp.")
        || !query.trace_source_id.starts_with("otlp.")
        || ExtensionId::parse(&query.harness_id).is_err()
        || ExtensionId::parse(&query.trace_source_id).is_err()
        || !valid_trace_id(&query.trace_id)
    {
        return Err(StoreError::Invalid(
            "trace source, owner, or identity is invalid",
        ));
    }
    let (snapshot_id, watermark) = resolve_snapshot(connection, query.snapshot_id)?;
    let Some(source_key) = lookup_source_key(connection, &query.trace_source_id)? else {
        return Ok(None);
    };
    let event_prefix = format!("otlp:{}:", query.trace_id);
    let prefix_end = format!("{event_prefix}~");
    let limit = i64::try_from(MAX_TRACE_SCOPE_ROWS + 1)
        .map_err(|_| StoreError::Invalid("trace scope budget is invalid"))?;
    let count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM (
            SELECT 1 FROM agenturm_observations
            WHERE source_key = ?1 AND event_id >= ?2 AND event_id < ?3
              AND scope = 'session' AND history_sequence <= ?4
            LIMIT ?5
         )",
        params![source_key, event_prefix, prefix_end, watermark, limit],
        |row| row.get(0),
    )?;
    let count =
        usize::try_from(count).map_err(|_| StoreError::Invalid("trace scope count is invalid"))?;
    if count > MAX_TRACE_SCOPE_ROWS {
        return Err(StoreError::TraceScopeTooLarge {
            max_rows: MAX_TRACE_SCOPE_ROWS,
        });
    }
    let mut scopes_statement = connection.prepare(
        "WITH retained AS MATERIALIZED (
            SELECT o.kind_json, o.session_key, o.turn_id, o.worker_id, o.kind_code
            FROM agenturm_observations AS o
            WHERE o.source_key = ?1 AND o.event_id >= ?2 AND o.event_id < ?3
              AND o.scope = 'session' AND o.history_sequence <= ?4
            LIMIT ?5
         )
         SELECT DISTINCT json_extract(r.kind_json, '$.target_source_id'),
                ss.session_id, r.turn_id, r.worker_id
         FROM retained AS r
         LEFT JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = r.session_key AND ss.source_key = ?1
         WHERE r.turn_id IS NOT NULL AND r.kind_code = 26
           AND json_extract(r.kind_json, '$.kind') = 'trace_span'
           AND json_extract(r.kind_json, '$.trace_id') = ?6
         LIMIT 2",
    )?;
    let scopes = scopes_statement
        .query_map(
            params![
                source_key,
                event_prefix,
                prefix_end,
                watermark,
                limit,
                query.trace_id
            ],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<Vec<u8>>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if scopes.len() != 1 {
        return Ok(None);
    }
    let (target, session_bytes, turn_id, worker_id) = scopes.into_iter().next().expect("one scope");
    let Some(session_bytes) = session_bytes else {
        return Ok(None);
    };
    let session_id = decode_stored_session(session_bytes)?;
    if target.as_deref() != Some(query.harness_id.as_str()) || session_id != query.session_id {
        return Ok(None);
    }
    let Some(turn_id) = turn_id else {
        return Ok(None);
    };
    let Some(native_key) = lookup_source_key(connection, &query.harness_id)? else {
        return Ok(None);
    };
    let Some(native_session_key) = lookup_session_key(connection, native_key, &query.session_id)?
    else {
        return Ok(None);
    };
    let anchor: bool = connection.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM agenturm_observations AS anchor
            WHERE anchor.source_key = ?1 AND anchor.session_key = ?2
              AND anchor.turn_id = ?3 AND anchor.worker_id IS ?4
              AND anchor.scope = 'session' AND anchor.history_sequence <= ?5
              AND anchor.kind_code <> 26
         )",
        params![
            native_key,
            native_session_key,
            turn_id,
            worker_id,
            watermark
        ],
        |row| row.get(0),
    )?;
    if !anchor {
        return Ok(None);
    }
    Ok(Some(ResolvedTraceTurn {
        turn_id,
        worker_id,
        snapshot_id,
    }))
}

pub(crate) fn resolve_trace_turn(
    connection: &Connection,
    query: &TraceTurnQuery,
) -> Result<Option<ResolvedTraceTurn>> {
    with_read_fence(connection, |connection| {
        resolve_trace_turn_in(connection, query)
    })
}

pub(crate) fn review_trace_turn(
    connection: &Connection,
    query: &TraceReviewQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<Option<ResolvedTraceReview>> {
    let page = &query.page;
    let harness_id = page
        .harness_id
        .clone()
        .ok_or(StoreError::Invalid("review requires a native source ID"))?;
    let session_id = page
        .session_id
        .clone()
        .ok_or(StoreError::Invalid("review requires a session ID"))?;
    let anchor = TraceTurnQuery {
        harness_id,
        session_id,
        trace_source_id: query.trace_source_id.clone(),
        trace_id: query.trace_id.clone(),
        snapshot_id: page.snapshot_id,
    };
    with_read_fence(connection, |connection| {
        let Some(turn) = resolve_trace_turn_in(connection, &anchor)? else {
            return Ok(None);
        };
        if query
            .expected_worker_id
            .as_ref()
            .is_some_and(|worker| turn.worker_id.as_ref() != Some(worker))
        {
            return Ok(None);
        }
        let mode = if query.linked_traces {
            HistoryMode::Linked {
                native_source_id: anchor.harness_id.as_str(),
                operation: None,
            }
        } else {
            HistoryMode::Unlinked
        };
        let (page, _) = query_history_core(
            connection,
            page,
            Some(&turn.turn_id),
            Some(turn.worker_id.as_deref()),
            mode,
            allowed_sources,
        )?;
        Ok(Some(ResolvedTraceReview {
            turn_id: turn.turn_id,
            worker_id: turn.worker_id,
            page,
        }))
    })
}

// ---------------------------------------------------------------------------
// Delegated compact usage, metric and evaluation/grant projections
// ---------------------------------------------------------------------------

pub(crate) fn query_usage_history(
    connection: &Connection,
    query: &UsageHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<UsageHistoryPage> {
    v2_projection_usage::query_usage_history(connection, query, allowed_sources)
}

#[cfg(test)]
pub(crate) fn query_usage_history_diagnostic_for_test(
    connection: &Connection,
    query: &UsageHistoryQuery,
    budget: usize,
    page_rows: usize,
) -> Result<(UsageHistoryPage, serde_json::Value)> {
    let (page, work) = v2_projection_usage::query_usage_history_diagnostic_for_test(
        connection, query, None, budget, budget, page_rows,
    )?;
    Ok((
        page,
        serde_json::json!({
            "raw_candidates": work.raw_usage_candidates,
            "raw_page_queries": work.raw_usage_pages,
            "raw_empty_pages": work.raw_usage_empty_pages,
            "raw_vm_steps": work.raw_usage_vm_steps,
            "all_counted_vm_steps": work.sqlite_vm_steps,
        }),
    ))
}

pub(crate) fn query_metric_history(
    connection: &Connection,
    query: &MetricHistoryQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<MetricHistoryPage> {
    v2_projection_metric::query_metric_history(connection, query, allowed_sources)
}

pub(crate) fn query_eval_outcomes(
    connection: &Connection,
    source: &ExtensionId,
    query: &EvalQuery,
) -> Result<EvalPage> {
    v2_projection_eval::query_eval_outcomes(connection, source, query)
}

pub(crate) fn query_eval_inventory(
    connection: &Connection,
    query: &EvalInventoryQuery,
) -> Result<crate::eval_inventory::EvalInventory> {
    v2_projection_eval::query_eval_inventory(connection, query)
}

pub(crate) fn query_selected_eval_outcomes(
    connection: &Connection,
    source: &ExtensionId,
    query: &SelectedEvalQuery,
) -> Result<Option<SelectedEvalPage>> {
    v2_projection_eval::query_selected_eval_outcomes(connection, source, query)
}

pub(crate) fn eval_outcome(
    connection: &Connection,
    source: &ExtensionId,
    trace_id: &str,
) -> Result<Option<RetainedEvalOutcome>> {
    v2_projection_eval::eval_outcome(connection, source, trace_id)
}

pub(crate) fn import_eval_outcomes(
    connection: &mut Connection,
    source: &ExtensionId,
    outcomes: &[EvalOutcome],
) -> Result<EvalImportReport> {
    v2_projection_eval::import_eval_outcomes(connection, source, outcomes)
}

pub(crate) fn import_eval_outcomes_with_details(
    connection: &mut Connection,
    source: &ExtensionId,
    outcomes: &[EvalOutcome],
    details: &[EvalDetailRecord],
) -> Result<EvalImportReport> {
    v2_projection_eval::import_eval_outcomes_with_details(connection, source, outcomes, details)
}

pub(crate) fn with_eval_result_detail<T>(
    connection: &Connection,
    selected: &EvalDetailSelection,
    consume: impl FnOnce(&EvalResultDetail) -> T,
) -> Result<Option<T>> {
    v2_projection_eval::with_eval_result_detail(connection, selected, None, consume)
}

pub(crate) fn with_failed_eval_finding<T>(
    connection: &Connection,
    selected: &EvalFindingSelection,
    consume: impl FnOnce(&EvalResultDetail) -> T,
) -> Result<Option<T>> {
    v2_projection_eval::with_eval_result_detail(
        connection,
        &selected.detail,
        Some(selected),
        consume,
    )
}

pub(crate) fn grant_content(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<ProjectionContentGrant> {
    v2_projection_eval::grant_content(connection, scope)
}

pub(crate) fn grant_metadata(
    connection: &Connection,
    scope: &MetadataGrantScope,
) -> Result<MetadataGrant> {
    v2_projection_eval::grant_metadata(connection, scope)
}

pub(crate) fn revoke_content(
    connection: &Connection,
    source_id: &ExtensionId,
    kind: ContentKind,
) -> Result<bool> {
    v2_projection_eval::revoke_content(connection, source_id, kind)
}

pub(crate) fn revoke_bound_metadata(
    connection: &Connection,
    scope: &MetadataGrantScope,
) -> Result<bool> {
    v2_projection_eval::revoke_bound_metadata(connection, scope)
}

pub(crate) fn revoke_bound_content(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<bool> {
    v2_projection_eval::revoke_bound_content(connection, scope)
}

pub(crate) fn revoke_source_content(
    connection: &Connection,
    source_id: &ExtensionId,
) -> Result<bool> {
    v2_projection_eval::revoke_source_content(connection, source_id)
}

pub(crate) fn current_content_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
) -> Result<Option<ProjectionContentGrant>> {
    v2_projection_eval::current_content_grant(connection, scope)
}

pub(crate) fn verify_content_grant(
    connection: &Connection,
    scope: &ContentGrantScope,
    grant: &ProjectionContentGrant,
) -> Result<()> {
    v2_projection_eval::verify_content_grant(connection, scope, grant)
}

pub(crate) fn current_user_text_evidence(
    connection: &Connection,
    scope: &ContentGrantScope,
    event_id: &str,
    revision: u32,
    worker_id: Option<&str>,
) -> Result<Option<UserTextEvidence>> {
    v2_projection_eval::current_user_text_evidence(connection, scope, event_id, revision, worker_id)
}

pub(crate) fn current_user_text_references(
    connection: &Connection,
    scope: &ContentGrantScope,
    session_id: &str,
    worker_id: Option<&str>,
) -> Result<Vec<(String, UserTextEvidence)>> {
    v2_projection_eval::current_user_text_references(connection, scope, session_id, worker_id)
}

pub(crate) fn current_codex_operation_evidence(
    connection: &Connection,
    scope: &ContentGrantScope,
    grant: &ProjectionContentGrant,
    selection: &CodexOperationSelection<'_>,
) -> Result<Option<CodexOperationEvidence>> {
    v2_projection_eval::current_codex_operation_evidence(connection, scope, grant, selection)
}

#[cfg(test)]
#[path = "v2_c09_tests.rs"]
mod c09_tests;
