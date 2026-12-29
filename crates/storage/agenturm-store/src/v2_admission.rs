//! Atomic compact observation admission for the opt-in Storage V2 candidate.
//!
//! # Candidate-only status and integration obligations
//!
//! This module is a crate-private candidate implementation used by the explicit
//! `CompactStore` API. It is not wired into legacy `Store::open`,
//! `Store::commit_batch`, app startup or automatic V2 enablement. The typed
//! wrapper retains the writer-lease and private-storage checks before calling
//! these crate-private functions, and no dual write to another engine is
//! permitted. External callers cannot reach these raw `Connection` APIs
//! because both the module and every entry point are crate-private.
//!
//! One Immediate writer transaction performs all validation, identity
//! interning (`v2_identity`), receipt/history batch allocation and digest
//! checks (`v2_receipts`), typed kind/state encoding (`v2_kind`), compact
//! observation writes, affected projections, private content receipt proofs,
//! compact telemetry payloads/tombstones, retired checkpoint metadata, source
//! cursor updates and snapshot watermark checks. Any validation, conflict,
//! retention or injected failure rolls back the complete transaction.
//!
//! # Schema composition and C01/C03 integration
//!
//! `create_schema` composes the shared C02 `v2_identity::create_schema` and C03
//! `v2_receipts::install_schema` fragments inside one transaction, removes the
//! C03 wide `agenturm_observations` placeholder table it creates, and installs
//! the C05 compact observation, identity-key and projection/state tables with
//! the C02 identity dictionaries and C03 receipt/history/retired tables.
//! C04 has no separate schema fragment: `v2_kind` supplies the stable versioned
//! integer codes stored in `kind_code`/`state_code`; the compact observation
//! schema CHECK hardcodes stable lifecycle kind code 9
//! (`v2_kind::KIND_CODE_LIFECYCLE`, `OBSERVATION_CODE_VERSION == 1`).
//! `validate_schema` validates the C02 dictionaries, the exact C03 receipt,
//! history and retired table SQL contracts, and the exact SQL of every compact
//! observation/projection/state table and index.
//!
//! Compact format v1 retains the exact C24 schema-36 object inventory. Format
//! v2 adds `agenturm_telemetry_payloads`; explicit open validates each version
//! against its own exact shape and never migrates a v1 file. C03
//! `v2_receipts::observation_reference` and
//! `v2_receipts::observation_digest` still query the legacy wide
//! `source_id`/`session_id` observation columns and are not compatible with
//! the compact observation table; C05 exposes
//! `compact_observation_reference`/`compact_observation_digest` for compact
//! rows, and the orchestrator/C06 must update C03 helpers or route callers.
//!
//! # Candidate limitations
//!
//! Compact span/log payload admission and push-export duplicate cursor
//! semantics are available only on format-v2 `CompactStore` instances, which
//! enforce the writer-lease and private-storage checks. Format-v1 instances
//! retain the prior C07/C08/C09 behavior and explicitly reject these newer
//! admission capabilities. Production activation remains separate. Compact
//! payload disclosure remains unported here: callers
//! must not read `agenturm_telemetry_payloads` without the existing
//! current-grant, history-identity, and snapshot fence. Admission nulls expired
//! payload JSON while preserving digests; no scheduled compact retention worker
//! is wired here.
//! Bounded observation snapshot reads here use the explicit compact read
//! boundary; C07 owns the full production newest-page cursor reader migration.

#![allow(dead_code)]

use super::evidence_locator::{self, EvidenceLocatorError, LocatorState, ObservationLocator};
use super::host_rollup::{
    self, HostBucketCursor, HostRollupLocator, HostRollupUpdate, HostRollupVersionCursor,
    HostSampleRecord,
};
use super::replay_index::{self, ReplayIndexError, RetiredEvent};
use super::rollup_bucket::{
    RollupCalendar, RollupError, TimeBucket, load_rollup_calendar_in, store_rollup_calendar_in,
};
use super::usage_rollup::{
    self, UsageAttribution, UsageBucketCursor, UsageEvidence, UsageRecord, UsageRollupLocator,
    UsageRollupUpdate, UsageRollupVersionCursor, UsageScope, UsageValues,
};
use super::v2_identity::{self, IdentityError, SourceKey};
use super::v2_kind::{self, KindCodeError};
use super::v2_receipts::{
    self, AdmissionOutcome, HistorySequence, ObservationReference, ReceiptError, ReceiptRecord,
    RecordOutcome, Sha256Digest,
};
use super::{
    MAX_OTLP_BATCH_SPANS, MAX_TELEMETRY_PAYLOAD_BATCH_BYTES, MAX_TELEMETRY_PAYLOAD_TEXT_BYTES,
    ObservationBatch, ObservationIdentity, ObservationKind, RetentionOutcome, StoreError,
    StoredObservation, StoredScope, TelemetryBinding, TelemetryLogText, TelemetryLogTextBinding,
    TelemetryPayloadRecord, bounded_text_preview,
};
use agenturm_kernel::{
    ExtensionId, Observation as KernelObservation,
    ObservationIdentity as KernelObservationIdentity, ObservationPosition,
    ObservationScope as KernelObservationScope, ReadIncarnation, ReadSnapshot, is_host_source,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum byte length of an external request identifier, matching the store.
pub(crate) const MAX_REQUEST_ID_BYTES: usize = 128;
const MAX_EVENT_ID_BYTES: usize = 256;
const MAX_DURABLE_SNAPSHOT_OBSERVATIONS: usize = agenturm_kernel::MAX_DURABLE_SNAPSHOT_OBSERVATIONS;
const REQUEST_INDEX_PAGE_ROWS: usize = 4096;
const CONTENT_PROOF_MAX_FIELDS: usize = 6;

macro_rules! define_schema_objects {
    ($(($kind:literal, $name:literal, $sql:literal)),+ $(,)?) => {
        pub(crate) const SCHEMA_FRAGMENT: &str = concat!($($sql, ";\n\n",)+);
        const SCHEMA_OBJECTS: &[(&str, &str, &str)] = &[$(($kind, $name, $sql)),+];
    };
}

// C05-owned compact observation, projection and state schema fragment.
// C02 dictionaries and the C03 receipt/history/retired tables are installed
// from their authoritative shared modules before this fragment; C03's wide
// observation table is removed in the same schema transaction and replaced
// by this compact observation table.
define_schema_objects!(
    (
        "table",
        "agenturm_store_meta",
        r#"CREATE TABLE agenturm_store_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
)"#
    ),
    (
        "table",
        "agenturm_observations",
        r#"CREATE TABLE agenturm_observations (
    source_key INTEGER NOT NULL
        REFERENCES agenturm_v2_source_keys(source_key),
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    history_sequence INTEGER NOT NULL
        CHECK (typeof(history_sequence) = 'integer' AND history_sequence > 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    scope TEXT NOT NULL CHECK (scope IN ('source', 'session')),
    session_key INTEGER REFERENCES agenturm_v2_session_keys(session_key),
    worker_id TEXT,
    turn_id TEXT,
    operation_id TEXT,
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    kind_json TEXT NOT NULL,
    kind_code INTEGER NOT NULL CHECK (kind_code > 0),
    state_code INTEGER CHECK (state_code IS NULL OR state_code > 0),
    CHECK ((scope = 'source' AND session_key IS NULL AND worker_id IS NULL
            AND turn_id IS NULL AND operation_id IS NULL)
        OR (scope = 'session' AND session_key IS NOT NULL)),
    CHECK ((kind_code = 9 AND state_code IS NOT NULL)
        OR (kind_code <> 9 AND state_code IS NULL)),
    PRIMARY KEY (source_key, event_id, revision),
    FOREIGN KEY (history_sequence) REFERENCES agenturm_history_batches(sequence)
        DEFERRABLE INITIALLY DEFERRED
)"#
    ),
    (
        "table",
        "agenturm_telemetry_payloads",
        r#"CREATE TABLE agenturm_telemetry_payloads (
    source_key INTEGER NOT NULL
        REFERENCES agenturm_v2_source_keys(source_key),
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision = 0),
    history_sequence INTEGER NOT NULL
        CHECK (typeof(history_sequence) = 'integer' AND history_sequence > 0),
    payload_digest BLOB NOT NULL
        CHECK (typeof(payload_digest) = 'blob' AND length(payload_digest) = 32),
    payload_json TEXT
        CHECK (payload_json IS NULL OR length(CAST(payload_json AS BLOB)) <= 24576),
    PRIMARY KEY (source_key, event_id, revision),
    FOREIGN KEY (history_sequence) REFERENCES agenturm_history_batches(sequence)
        DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID"#
    ),
    (
        "index",
        "agenturm_observations_by_session",
        r#"CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_key, observed_at_unix_ns, event_id, revision)"#
    ),
    (
        "table",
        "agenturm_source_state",
        r#"CREATE TABLE agenturm_source_state (
    source_id TEXT PRIMARY KEY NOT NULL,
    cursor TEXT NOT NULL
)"#
    ),
    (
        "table",
        "agenturm_retention_state",
        r#"CREATE TABLE agenturm_retention_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
    snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
    minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
)"#
    ),
    (
        "table",
        "agenturm_content_cursor_proofs",
        r#"CREATE TABLE agenturm_content_cursor_proofs (
    request_id TEXT PRIMARY KEY NOT NULL REFERENCES agenturm_ingest_receipts(request_id),
    cursor TEXT NOT NULL
)"#
    ),
    (
        "table",
        "agenturm_session_summaries",
        r#"CREATE TABLE agenturm_session_summaries (
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    last_activity_unix_ns INTEGER NOT NULL,
    observation_count INTEGER NOT NULL CHECK (observation_count > 0),
    latest_sequence INTEGER NOT NULL,
    PRIMARY KEY (source_id, session_id)
)"#
    ),
    (
        "index",
        "agenturm_session_summaries_by_activity",
        r#"CREATE INDEX agenturm_session_summaries_by_activity
    ON agenturm_session_summaries (last_activity_unix_ns DESC, source_id DESC, session_id DESC)"#
    ),
    (
        "table",
        "agenturm_request_index",
        r#"CREATE TABLE agenturm_request_index (
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    observed_at_unix_ns INTEGER NOT NULL CHECK (observed_at_unix_ns >= 0),
    turn_id TEXT,
    worker_id TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('approval', 'user_input')),
    reason TEXT NOT NULL,
    request_id TEXT,
    valid_from INTEGER NOT NULL CHECK (valid_from >= 0),
    valid_until INTEGER CHECK (valid_until > valid_from),
    PRIMARY KEY (source_id, session_id, event_id, valid_from)
)"#
    ),
    (
        "index",
        "agenturm_request_index_active",
        r#"CREATE UNIQUE INDEX agenturm_request_index_active
    ON agenturm_request_index (source_id, session_id, event_id) WHERE valid_until IS NULL"#
    ),
    (
        "index",
        "agenturm_request_index_closed",
        r#"CREATE INDEX agenturm_request_index_closed
    ON agenturm_request_index (valid_until) WHERE valid_until IS NOT NULL"#
    ),
    (
        "index",
        "agenturm_request_index_by_age",
        r#"CREATE INDEX agenturm_request_index_by_age
    ON agenturm_request_index ((observed_at_unix_ns=0), observed_at_unix_ns,
                               source_id, session_id, event_id, revision)"#
    ),
    (
        "table",
        "agenturm_request_index_state",
        r#"CREATE TABLE agenturm_request_index_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    ready INTEGER NOT NULL CHECK (ready IN (0, 1)),
    ready_from INTEGER NOT NULL CHECK (ready_from >= 0),
    legacy_watermark INTEGER NOT NULL CHECK (legacy_watermark >= 0),
    position TEXT,
    end_position TEXT
)"#
    ),
);

/// Exact C03 receipt/history/retired table contracts composed by this module.
const C03_RECEIPT_SCHEMA_OBJECTS: &[(&str, &str, &str)] = &[
    (
        "table",
        "agenturm_ingest_receipts",
        r#"CREATE TABLE agenturm_ingest_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL,
    batch_digest BLOB NOT NULL
        CHECK (typeof(batch_digest) = 'blob' AND length(batch_digest) = 32),
    event_count INTEGER NOT NULL CHECK (event_count >= 0)
)"#,
    ),
    (
        "table",
        "agenturm_history_batches",
        r#"CREATE TABLE agenturm_history_batches (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT NOT NULL UNIQUE,
    admitted_at_unix_ns INTEGER NOT NULL DEFAULT 0
        CHECK (admitted_at_unix_ns >= 0),
    FOREIGN KEY (request_id) REFERENCES agenturm_ingest_receipts(request_id)
)"#,
    ),
    (
        "table",
        "agenturm_retired_observations",
        r#"CREATE TABLE agenturm_retired_observations (
    source_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 0),
    event_digest BLOB NOT NULL
        CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
    PRIMARY KEY (source_id, event_id, revision)
)"#,
    ),
];

#[derive(Debug)]
pub(crate) enum AdmissionError {
    Invalid(&'static str),
    RequestConflict,
    StaleCursor,
    EventConflict { event_id: String },
    CorruptState(&'static str),
    InjectedFailure,
    ExpiredHistorySnapshot { minimum_snapshot_id: ReadSnapshot },
    SnapshotReplaced,
    Receipt(ReceiptError),
    Kind(KindCodeError),
    Sqlite(rusqlite::Error),
    Serialization(serde_json::Error),
    ReplayIndex(ReplayIndexError),
    Locator(EvidenceLocatorError),
    Rollup(RollupError),
}

#[derive(Clone, Copy)]
struct CompactAdmissionFeatures {
    telemetry_payload_table: bool,
    replay_index: bool,
    locator_ledger: bool,
    rollups: bool,
}

fn usage_scopes_for_observation(
    source_id: &str,
    observation: &StoredObservation,
    attributed_source: Option<&str>,
) -> Result<Vec<UsageScope>, AdmissionError> {
    let session_id = observation.identity.session_id.clone();
    let mut scopes = std::collections::BTreeSet::new();
    scopes.insert(
        UsageScope::new(source_id.to_owned(), None)
            .map_err(|error| AdmissionError::Rollup(error.to_owned()))?,
    );
    if let Some(session_id) = session_id.clone() {
        scopes.insert(
            UsageScope::new(source_id.to_owned(), Some(session_id))
                .map_err(|error| AdmissionError::Rollup(error.to_owned()))?,
        );
    }
    if let Some(target_source_id) = attributed_source {
        scopes.insert(
            UsageScope::new(target_source_id.to_owned(), None)
                .map_err(|error| AdmissionError::Rollup(error.to_owned()))?,
        );
        if let Some(session_id) = session_id {
            scopes.insert(
                UsageScope::new(target_source_id.to_owned(), Some(session_id))
                    .map_err(|error| AdmissionError::Rollup(error.to_owned()))?,
            );
        }
    }
    Ok(scopes.into_iter().collect())
}

fn resolve_persisted_span_target_in(
    transaction: &Transaction<'_>,
    trace_id: &str,
    span_id: &str,
) -> Result<Option<String>, AdmissionError> {
    let event_id = format!("otlp:{trace_id}:{span_id}");
    transaction
        .query_row(
            "SELECT json_extract(kind_json, '$.target_source_id')
             FROM agenturm_observations
             WHERE event_id = ?1 AND kind_code = 26
               AND json_extract(kind_json, '$.kind') = 'trace_span'
               AND json_extract(kind_json, '$.trace_id') = ?2
               AND json_extract(kind_json, '$.span_id') = ?3
             ORDER BY history_sequence DESC, revision DESC
             LIMIT 1",
            params![event_id, trace_id, span_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map(Option::flatten)
        .map_err(AdmissionError::from)
}

#[allow(clippy::too_many_arguments)]
fn apply_usage_rollup_observation_in(
    transaction: &Transaction<'_>,
    source_id: &str,
    observation: &StoredObservation,
    history_sequence: i64,
    cutoff_unix_ns: u64,
    calendar: &RollupCalendar,
    span_targets: &BTreeMap<(String, String), String>,
) -> Result<(), AdmissionError> {
    match &observation.kind {
        ObservationKind::CreditUsage { nanocredits } => apply_usage_rollup_record_in(
            transaction,
            source_id,
            observation,
            UsageEvidence::CreditUsage {
                nanocredits: *nanocredits,
            },
            history_sequence,
            cutoff_unix_ns,
            calendar,
            false,
        ),
        ObservationKind::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            total_tokens,
        } => apply_usage_rollup_record_in(
            transaction,
            source_id,
            observation,
            UsageEvidence::Native(UsageValues::new([
                *input_tokens,
                *output_tokens,
                *cache_read_tokens,
                *cache_write_tokens,
                None,
                *total_tokens,
            ])),
            history_sequence,
            cutoff_unix_ns,
            calendar,
            false,
        ),
        ObservationKind::SpanTokenUsage(span) => {
            let attribution =
                span.target_source_id
                    .as_ref()
                    .map(|target_source_id| UsageAttribution {
                        target_source_id: target_source_id.clone(),
                        target_session_id: observation.identity.session_id.clone(),
                    });
            apply_usage_rollup_record_in(
                transaction,
                source_id,
                observation,
                UsageEvidence::Span {
                    values: UsageValues::new([
                        span.input_tokens,
                        span.output_tokens,
                        span.cache_read_input_tokens,
                        span.cache_write_input_tokens,
                        span.reasoning_output_tokens,
                        span.total_tokens,
                    ]),
                    attribution,
                },
                history_sequence,
                cutoff_unix_ns,
                calendar,
                false,
            )
        }
        ObservationKind::ReportedCost(cost) => {
            let mut unresolved_attribution = false;
            let attribution = match &cost.span {
                Some(span) => {
                    let target = match span_targets
                        .get(&(span.trace_id.clone(), span.span_id.clone()))
                        .cloned()
                    {
                        Some(target) => Some(target),
                        None => resolve_persisted_span_target_in(
                            transaction,
                            &span.trace_id,
                            &span.span_id,
                        )?,
                    };
                    match target {
                        Some(target_source_id) => match observation.identity.session_id.clone() {
                            Some(target_session_id) => Some(UsageAttribution {
                                target_source_id,
                                target_session_id: Some(target_session_id),
                            }),
                            None => {
                                unresolved_attribution = true;
                                None
                            }
                        },
                        None => {
                            unresolved_attribution = true;
                            None
                        }
                    }
                }
                None => None,
            };
            apply_usage_rollup_record_in(
                transaction,
                source_id,
                observation,
                UsageEvidence::ReportedCost {
                    currency: cost.currency.clone(),
                    nanounits: cost.nanounits,
                    attribution,
                },
                history_sequence,
                cutoff_unix_ns,
                calendar,
                unresolved_attribution,
            )
        }
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_usage_rollup_record_in(
    transaction: &Transaction<'_>,
    source_id: &str,
    observation: &StoredObservation,
    evidence: UsageEvidence,
    history_sequence: i64,
    cutoff_unix_ns: u64,
    calendar: &RollupCalendar,
    unresolved_attribution: bool,
) -> Result<(), AdmissionError> {
    if observation.observed_at_unix_ns == 0 {
        return Err(AdmissionError::Rollup(
            "rollup observation timestamp is zero and cannot be bucketed".into(),
        ));
    }
    let current_bucket = calendar
        .daily_bucket(observation.observed_at_unix_ns)
        .map_err(|error| AdmissionError::Rollup(error.to_owned()))?;
    let attributed_source = match &evidence {
        UsageEvidence::Span {
            attribution: Some(target),
            ..
        }
        | UsageEvidence::ReportedCost {
            attribution: Some(target),
            ..
        } => Some(target.target_source_id.clone()),
        _ => None,
    };
    let record = UsageRecord {
        source_id: source_id.to_owned(),
        event_id: observation.event_id.clone(),
        revision: observation.revision,
        observed_at_unix_ns: observation.observed_at_unix_ns,
        session_id: observation.identity.session_id.clone(),
        unresolved_attribution,
        evidence,
    };
    let scopes =
        usage_scopes_for_observation(source_id, observation, attributed_source.as_deref())?;
    let previous =
        usage_rollup::load_usage_locator_in(transaction, source_id, &observation.event_id)?;
    if previous
        .as_ref()
        .is_some_and(|previous| record.revision < previous.revision)
    {
        return Ok(());
    }
    let mut expired_target = false;
    if let Some(previous) = &previous {
        for (scope, bucket) in &previous.targets {
            if usage_rollup::usage_rollup_target_expired_in(
                transaction,
                scope,
                bucket,
                source_id,
                &observation.event_id,
            )? {
                expired_target = true;
                break;
            }
        }
    }
    let targets = if expired_target {
        previous
            .as_ref()
            .map(|previous| previous.targets.iter().cloned().collect())
            .unwrap_or_default()
    } else {
        resolve_usage_rollup_targets(
            previous.as_ref(),
            scopes,
            &current_bucket,
            observation.observed_at_unix_ns,
        )?
    };
    for (scope, bucket) in &targets {
        let update = UsageRollupUpdate {
            scope: scope.clone(),
            bucket: bucket.clone(),
            history_sequence,
            record: record.clone(),
        };
        if expired_target {
            usage_rollup::apply_expired_usage_rollup_correction_in(transaction, &update)?;
        } else {
            usage_rollup::apply_usage_rollup_in(transaction, &update)?;
        }
        usage_rollup::expire_usage_rollup_details_in(
            transaction,
            scope,
            bucket,
            history_sequence,
            cutoff_unix_ns,
        )?;
    }
    if previous
        .as_ref()
        .is_none_or(|previous| record.revision > previous.revision)
    {
        usage_rollup::store_usage_locator_in(
            transaction,
            &UsageRollupLocator {
                source_id: source_id.to_owned(),
                event_id: observation.event_id.clone(),
                revision: record.revision,
                targets: targets.into_iter().collect(),
            },
        )?;
    }
    Ok(())
}

fn resolve_usage_rollup_targets(
    previous: Option<&UsageRollupLocator>,
    scopes: Vec<UsageScope>,
    current_bucket: &TimeBucket,
    observed_at_unix_ns: u64,
) -> Result<BTreeSet<(UsageScope, TimeBucket)>, AdmissionError> {
    let mut targets = BTreeSet::new();
    if let Some(previous) = previous {
        targets.extend(previous.targets.iter().cloned());
    }
    for scope in scopes {
        let existing: Vec<&TimeBucket> = previous
            .map(|previous| {
                previous
                    .targets
                    .iter()
                    .filter(|(existing_scope, _)| existing_scope == &scope)
                    .map(|(_, bucket)| bucket)
                    .collect()
            })
            .unwrap_or_default();
        if existing.is_empty() {
            targets.insert((scope, current_bucket.clone()));
            continue;
        }
        if targets.contains(&(scope.clone(), current_bucket.clone())) {
            continue;
        }
        if existing
            .iter()
            .any(|bucket| bucket.contains(observed_at_unix_ns))
        {
            continue;
        }
        if existing
            .iter()
            .any(|bucket| bucket.timezone_id() == current_bucket.timezone_id())
        {
            targets.insert((scope, current_bucket.clone()));
            continue;
        }
        return Err(AdmissionError::Rollup(
            "rollup calendar cannot represent corrected rollup target".into(),
        ));
    }
    Ok(targets)
}

fn resolve_host_rollup_targets(
    previous: Option<&HostRollupLocator>,
    current_bucket: &TimeBucket,
    observed_at_unix_ns: u64,
) -> Result<BTreeSet<TimeBucket>, AdmissionError> {
    let mut targets = BTreeSet::new();
    if let Some(previous) = previous {
        targets.extend(previous.targets.iter().cloned());
        if targets.contains(current_bucket) {
            return Ok(targets);
        }
        if previous.targets.is_empty() {
            targets.insert(current_bucket.clone());
            return Ok(targets);
        }
        if previous
            .targets
            .iter()
            .any(|bucket| bucket.contains(observed_at_unix_ns))
        {
            return Ok(targets);
        }
        if previous
            .targets
            .iter()
            .any(|bucket| bucket.timezone_id() == current_bucket.timezone_id())
        {
            targets.insert(current_bucket.clone());
            return Ok(targets);
        }
        return Err(AdmissionError::Rollup(
            "rollup calendar cannot represent corrected rollup target".into(),
        ));
    }
    targets.insert(current_bucket.clone());
    Ok(targets)
}

fn apply_host_rollup_observation_in(
    transaction: &Transaction<'_>,
    source_id: &str,
    observation: &StoredObservation,
    history_sequence: i64,
    cutoff_unix_ns: u64,
    calendar: &RollupCalendar,
) -> Result<(), AdmissionError> {
    let ObservationKind::HostSample(sample) = &observation.kind else {
        return Ok(());
    };
    if !is_host_source(source_id) {
        return Ok(());
    }
    if observation.observed_at_unix_ns == 0 {
        return Err(AdmissionError::Rollup(
            "rollup observation timestamp is zero and cannot be bucketed".into(),
        ));
    }
    let current_bucket = calendar
        .hourly_bucket(observation.observed_at_unix_ns)
        .map_err(|error| AdmissionError::Rollup(error.to_owned()))?;
    let record = HostSampleRecord {
        source_id: source_id.to_owned(),
        event_id: observation.event_id.clone(),
        revision: observation.revision,
        observed_at_unix_ns: observation.observed_at_unix_ns,
        sample: sample.clone(),
    };
    let previous =
        host_rollup::load_host_locator_in(transaction, source_id, &observation.event_id)?;
    if previous
        .as_ref()
        .is_some_and(|previous| record.revision < previous.revision)
    {
        return Ok(());
    }
    let mut expired_target = false;
    if let Some(previous) = &previous {
        for bucket in &previous.targets {
            if host_rollup::host_rollup_target_expired_in(
                transaction,
                source_id,
                bucket,
                &observation.event_id,
            )? {
                expired_target = true;
                break;
            }
        }
    }
    let targets = if expired_target {
        previous
            .as_ref()
            .map(|previous| previous.targets.iter().cloned().collect())
            .unwrap_or_default()
    } else {
        resolve_host_rollup_targets(
            previous.as_ref(),
            &current_bucket,
            observation.observed_at_unix_ns,
        )?
    };
    for bucket in &targets {
        let update = HostRollupUpdate {
            source_id: source_id.to_owned(),
            bucket: bucket.clone(),
            history_sequence,
            record: record.clone(),
        };
        if expired_target {
            host_rollup::apply_expired_host_rollup_correction_in(transaction, &update)?;
        } else {
            host_rollup::apply_host_rollup_in(transaction, &update)?;
        }
        host_rollup::expire_host_rollup_details_in(
            transaction,
            source_id,
            bucket,
            history_sequence,
            cutoff_unix_ns,
        )?;
    }
    if previous
        .as_ref()
        .is_none_or(|previous| record.revision > previous.revision)
    {
        host_rollup::store_host_locator_in(
            transaction,
            &HostRollupLocator {
                source_id: source_id.to_owned(),
                event_id: observation.event_id.clone(),
                revision: record.revision,
                targets: targets.into_iter().collect(),
            },
        )?;
    }
    Ok(())
}

pub(super) fn table_exists_in(connection: &Connection, name: &str) -> Result<bool, AdmissionError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}

const COMPACT_RETENTION_JOB_KEY: &str = "e06.compact_retention_job";
const COMPACT_RETENTION_BATCH_LIMIT: usize = 100;
const MAX_COMPACT_RETENTION_BATCH_LIMIT: usize = 4096;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactRetentionJob {
    cutoff_unix_ns: i64,
    phase: CompactRetentionPhase,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum CompactRetentionPhase {
    UsageBuckets {
        cursor: Option<UsageBucketCursor>,
    },
    HostBuckets {
        cursor: Option<HostBucketCursor>,
    },
    Observations {
        cursor: Option<ObservationsCursor>,
    },
    UsageVersions {
        cursor: Option<UsageRollupVersionCursor>,
    },
    HostVersions {
        cursor: Option<HostRollupVersionCursor>,
    },
    EvalOutcomes {
        cursor: Option<EvalRetentionCursor>,
    },
    EvalDetails {
        cursor: Option<EvalRetentionCursor>,
    },
}

impl CompactRetentionPhase {
    fn start() -> Self {
        Self::UsageBuckets { cursor: None }
    }

    fn advance(self) -> Option<Self> {
        match self {
            Self::UsageBuckets { .. } => Some(Self::HostBuckets { cursor: None }),
            Self::HostBuckets { .. } => Some(Self::Observations { cursor: None }),
            Self::Observations { .. } => Some(Self::UsageVersions { cursor: None }),
            Self::UsageVersions { .. } => Some(Self::HostVersions { cursor: None }),
            Self::HostVersions { .. } => Some(Self::EvalOutcomes { cursor: None }),
            Self::EvalOutcomes { .. } => Some(Self::EvalDetails { cursor: None }),
            Self::EvalDetails { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservationsCursor {
    source_key: i64,
    event_id: String,
    revision: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EvalRetentionCursor {
    trace_source_id: String,
    trace_id: String,
    revision: i64,
}

struct PhaseBatchOutcome {
    phase: CompactRetentionPhase,
    exhausted: bool,
    selected: usize,
    removed: usize,
}

fn run_compact_retention_phase(
    transaction: &Transaction<'_>,
    phase: CompactRetentionPhase,
    cutoff_i: i64,
    head: i64,
    limit: usize,
) -> Result<PhaseBatchOutcome, AdmissionError> {
    match phase {
        CompactRetentionPhase::UsageBuckets { cursor } => {
            if !table_exists_in(transaction, "agenturm_e06_usage_rollups")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::UsageBuckets { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let rows = usage_rollup::list_usage_rollup_buckets_batch_in(
                transaction,
                cursor.as_ref(),
                limit,
            )?;
            let selected = rows.len();
            let mut next_cursor = None;
            for (scope, bucket) in &rows {
                usage_rollup::expire_usage_rollup_details_in(
                    transaction,
                    scope,
                    bucket,
                    head,
                    u64::try_from(cutoff_i).map_err(|_| {
                        AdmissionError::Invalid("retention cutoff must be nonnegative")
                    })?,
                )?;
                next_cursor = Some(UsageBucketCursor::from_bucket(scope, bucket)?);
            }
            let exhausted = selected < limit;
            let stored_cursor = if exhausted { None } else { next_cursor };
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::UsageBuckets {
                    cursor: stored_cursor,
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
        CompactRetentionPhase::HostBuckets { cursor } => {
            if !table_exists_in(transaction, "agenturm_e06_host_rollups")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::HostBuckets { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let rows = host_rollup::list_host_rollup_buckets_batch_in(
                transaction,
                cursor.as_ref(),
                limit,
            )?;
            let selected = rows.len();
            let mut next_cursor = None;
            for (source_id, bucket) in &rows {
                host_rollup::expire_host_rollup_details_in(
                    transaction,
                    source_id,
                    bucket,
                    head,
                    u64::try_from(cutoff_i).map_err(|_| {
                        AdmissionError::Invalid("retention cutoff must be nonnegative")
                    })?,
                )?;
                next_cursor = Some(HostBucketCursor::from_bucket(source_id, bucket)?);
            }
            let exhausted = selected < limit;
            let stored_cursor = if exhausted { None } else { next_cursor };
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::HostBuckets {
                    cursor: stored_cursor,
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
        CompactRetentionPhase::Observations { cursor } => {
            let cursor_source = cursor.as_ref().map(|value| value.source_key);
            let cursor_event = cursor.as_ref().map(|value| value.event_id.as_str());
            let cursor_revision = cursor.as_ref().map(|value| value.revision);
            let rows = {
                let mut statement = transaction.prepare(
                    "SELECT o.source_key, CAST(s.source_id AS TEXT), o.event_id, o.revision,
                            o.event_digest
                     FROM agenturm_observations AS o
                     JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                     WHERE o.observed_at_unix_ns < ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM agenturm_history_batches AS batch
                           WHERE batch.sequence = o.history_sequence
                             AND batch.admitted_at_unix_ns >= ?1
                             AND o.observed_at_unix_ns = 0
                             AND o.revision = 0
                             AND o.kind_code = 1
                             AND o.scope = 'session'
                             AND o.turn_id IS NULL
                             AND o.operation_id IS NULL
                             AND json_extract(o.kind_json, '$.kind') = 'activity'
                             AND json_extract(o.kind_json, '$.category') = 'session_discovered'
                       )
                       AND (?2 IS NULL OR
                            (o.source_key, o.event_id, o.revision) > (?3, ?4, ?5))
                     ORDER BY o.source_key, o.event_id, o.revision
                     LIMIT ?6",
                )?;
                let mapped = statement.query_map(
                    params![
                        cutoff_i,
                        cursor_source,
                        cursor_source,
                        cursor_event,
                        cursor_revision,
                        i64::try_from(limit).map_err(|_| AdmissionError::Invalid(
                            "retention batch limit is invalid"
                        ))?
                    ],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, Vec<u8>>(4)?,
                        ))
                    },
                )?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row?);
                }
                collected
            };
            let selected = rows.len();
            let has_telemetry = table_exists_in(transaction, "agenturm_telemetry_payloads")?;
            let cutoff_u64 = u64::try_from(cutoff_i)
                .map_err(|_| AdmissionError::Invalid("retention cutoff must be nonnegative"))?;
            let mut next_cursor = None;
            for (source_key, source_id, event_id, revision, event_digest) in &rows {
                // Fold any retained details for this observation before its
                // source rows are deleted. This also covers observations
                // admitted after an earlier bucket-enumeration batch in a
                // resumed retention run, so no bucket contribution is dropped.
                if let Some(locator) =
                    usage_rollup::load_usage_locator_in(transaction, source_id, event_id)?
                {
                    for (scope, bucket) in &locator.targets {
                        usage_rollup::expire_usage_rollup_details_in(
                            transaction,
                            scope,
                            bucket,
                            head,
                            cutoff_u64,
                        )?;
                    }
                }
                if let Some(locator) =
                    host_rollup::load_host_locator_in(transaction, source_id, event_id)?
                {
                    for bucket in &locator.targets {
                        host_rollup::expire_host_rollup_details_in(
                            transaction,
                            source_id,
                            bucket,
                            head,
                            cutoff_u64,
                        )?;
                    }
                }
                if has_telemetry {
                    transaction.execute(
                        "UPDATE agenturm_telemetry_payloads SET payload_json = NULL
                         WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3
                           AND payload_json IS NOT NULL",
                        params![source_key, event_id, revision],
                    )?;
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO agenturm_retired_observations
                        (source_id, event_id, revision, event_digest)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![source_id, event_id, revision, event_digest],
                )?;
                transaction.execute(
                    "DELETE FROM agenturm_observations
                     WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                    params![source_key, event_id, revision],
                )?;
                // Retain rollup locators after observation pruning: folded
                // bucket contributions still need their target identity so a
                // later moved correction cannot be inserted into a second
                // bucket and double count.
                next_cursor = Some(ObservationsCursor {
                    source_key: *source_key,
                    event_id: event_id.clone(),
                    revision: *revision,
                });
            }
            let exhausted = selected < limit;
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::Observations {
                    cursor: if exhausted { None } else { next_cursor },
                },
                exhausted,
                selected,
                removed: selected,
            })
        }
        CompactRetentionPhase::UsageVersions { cursor } => {
            if !table_exists_in(transaction, "agenturm_e06_usage_rollups")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::UsageVersions { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let (next_cursor, exhausted, selected) =
                usage_rollup::cleanup_usage_rollup_versions_batch_in(
                    transaction,
                    head,
                    cursor.as_ref(),
                    limit,
                )?;
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::UsageVersions {
                    cursor: if exhausted { None } else { next_cursor },
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
        CompactRetentionPhase::HostVersions { cursor } => {
            if !table_exists_in(transaction, "agenturm_e06_host_rollups")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::HostVersions { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let (next_cursor, exhausted, selected) =
                host_rollup::cleanup_host_rollup_versions_batch_in(
                    transaction,
                    head,
                    cursor.as_ref(),
                    limit,
                )?;
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::HostVersions {
                    cursor: if exhausted { None } else { next_cursor },
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
        CompactRetentionPhase::EvalOutcomes { cursor } => {
            if !table_exists_in(transaction, "agenturm_eval_outcomes")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::EvalOutcomes { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let cursor_source = cursor.as_ref().map(|value| value.trace_source_id.as_str());
            let cursor_trace = cursor.as_ref().map(|value| value.trace_id.as_str());
            let cursor_revision = cursor.as_ref().map(|value| value.revision);
            let rows = {
                let mut statement = transaction.prepare(
                    "SELECT trace_source_id, trace_id, revision
                     FROM agenturm_eval_outcomes
                     WHERE outcome_json IS NOT NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM agenturm_observations AS o
                           JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                           WHERE s.source_id = CAST(agenturm_eval_outcomes.trace_source_id AS BLOB)
                             AND o.scope = 'session' AND o.kind_code = 26
                             AND json_extract(o.kind_json, '$.kind') = 'trace_span'
                             AND json_extract(o.kind_json, '$.trace_id') = agenturm_eval_outcomes.trace_id
                       )
                       AND (?1 IS NULL OR
                            (trace_source_id, trace_id, revision) > (?2, ?3, ?4))
                     ORDER BY trace_source_id, trace_id, revision
                     LIMIT ?5",
                )?;
                let mapped = statement.query_map(
                    params![
                        cursor_source,
                        cursor_source,
                        cursor_trace,
                        cursor_revision,
                        i64::try_from(limit).map_err(|_| AdmissionError::Invalid(
                            "retention batch limit is invalid"
                        ))?
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row?);
                }
                collected
            };
            let selected = rows.len();
            let mut next_cursor = None;
            for (trace_source_id, trace_id, revision) in &rows {
                transaction.execute(
                    "UPDATE agenturm_eval_outcomes SET outcome_json = NULL
                     WHERE trace_source_id = ?1 AND trace_id = ?2 AND revision = ?3",
                    params![trace_source_id, trace_id, revision],
                )?;
                next_cursor = Some(EvalRetentionCursor {
                    trace_source_id: trace_source_id.clone(),
                    trace_id: trace_id.clone(),
                    revision: *revision,
                });
            }
            let exhausted = selected < limit;
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::EvalOutcomes {
                    cursor: if exhausted { None } else { next_cursor },
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
        CompactRetentionPhase::EvalDetails { cursor } => {
            if !table_exists_in(transaction, "agenturm_eval_details")? {
                return Ok(PhaseBatchOutcome {
                    phase: CompactRetentionPhase::EvalDetails { cursor: None },
                    exhausted: true,
                    selected: 0,
                    removed: 0,
                });
            }
            let cursor_source = cursor.as_ref().map(|value| value.trace_source_id.as_str());
            let cursor_trace = cursor.as_ref().map(|value| value.trace_id.as_str());
            let cursor_revision = cursor.as_ref().map(|value| value.revision);
            let rows = {
                let mut statement = transaction.prepare(
                    "SELECT trace_source_id, trace_id, revision
                     FROM agenturm_eval_details AS d
                     WHERE detail_json IS NOT NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM agenturm_observations AS o
                           JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                           WHERE s.source_id = CAST(d.trace_source_id AS BLOB)
                             AND o.event_id = d.support_event_id
                             AND o.revision = d.support_revision
                       )
                       AND (?1 IS NULL OR
                            (trace_source_id, trace_id, revision) > (?2, ?3, ?4))
                     ORDER BY trace_source_id, trace_id, revision
                     LIMIT ?5",
                )?;
                let mapped = statement.query_map(
                    params![
                        cursor_source,
                        cursor_source,
                        cursor_trace,
                        cursor_revision,
                        i64::try_from(limit).map_err(|_| AdmissionError::Invalid(
                            "retention batch limit is invalid"
                        ))?
                    ],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row?);
                }
                collected
            };
            let selected = rows.len();
            let mut next_cursor = None;
            for (trace_source_id, trace_id, revision) in &rows {
                transaction.execute(
                    "UPDATE agenturm_eval_details SET detail_json = NULL
                     WHERE trace_source_id = ?1 AND trace_id = ?2 AND revision = ?3",
                    params![trace_source_id, trace_id, revision],
                )?;
                next_cursor = Some(EvalRetentionCursor {
                    trace_source_id: trace_source_id.clone(),
                    trace_id: trace_id.clone(),
                    revision: *revision,
                });
            }
            let exhausted = selected < limit;
            Ok(PhaseBatchOutcome {
                phase: CompactRetentionPhase::EvalDetails {
                    cursor: if exhausted { None } else { next_cursor },
                },
                exhausted,
                selected,
                removed: 0,
            })
        }
    }
}

fn load_compact_retention_job(
    transaction: &Transaction<'_>,
) -> Result<Option<CompactRetentionJob>, AdmissionError> {
    let value: Option<String> = transaction
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [COMPACT_RETENTION_JOB_KEY],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| {
            serde_json::from_str(&value).map_err(|_| {
                AdmissionError::CorruptState("compact retention job metadata is invalid")
            })
        })
        .transpose()
}

fn store_compact_retention_job(
    transaction: &Transaction<'_>,
    job: &CompactRetentionJob,
) -> Result<(), AdmissionError> {
    let value = serde_json::to_string(job)
        .map_err(|_| AdmissionError::CorruptState("compact retention job serialization failed"))?;
    transaction.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![COMPACT_RETENTION_JOB_KEY, value],
    )?;
    Ok(())
}

fn advance_compact_retention_state(
    transaction: &Transaction<'_>,
    state: RetentionState,
    head: i64,
    final_cutoff: Option<i64>,
) -> Result<i64, AdmissionError> {
    let new_offset = state
        .snapshot_offset
        .checked_add(1)
        .ok_or(AdmissionError::Invalid(
            "history snapshot offset is exhausted",
        ))?;
    let barrier = snapshot_id(head, new_offset)?;
    if let Some(cutoff) = final_cutoff {
        transaction.execute(
            "UPDATE agenturm_retention_state
             SET cutoff_unix_ns = ?1, snapshot_offset = ?2, minimum_snapshot_id = ?3
             WHERE singleton = 1",
            params![cutoff, new_offset, barrier],
        )?;
    } else {
        transaction.execute(
            "UPDATE agenturm_retention_state
             SET snapshot_offset = ?1, minimum_snapshot_id = ?2
             WHERE singleton = 1",
            params![new_offset, barrier],
        )?;
    }
    Ok(barrier)
}

/// Removes one bounded, committed, resumable batch of expired compact data.
/// Every phase persists its cursor and the advanced retention barrier in the
/// same transaction; no phase scans or mutates an unbounded row set.
pub(crate) fn prune_compact_observations_batch_before(
    connection: &mut Connection,
    cutoff: u64,
    limit: usize,
) -> Result<(RetentionOutcome, bool), AdmissionError> {
    if limit == 0 || limit > MAX_COMPACT_RETENTION_BATCH_LIMIT {
        return Err(AdmissionError::Invalid(
            "compact retention batch limit is out of range",
        ));
    }
    let cutoff_i = i64::try_from(cutoff)
        .map_err(|_| AdmissionError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let state = read_retention_state(&transaction)?;
    let incarnation = read_incarnation(&transaction)?;
    if cutoff_i < state.cutoff_unix_ns {
        return Err(AdmissionError::Invalid("retention cutoff cannot decrease"));
    }
    let existing_job = load_compact_retention_job(&transaction)?;
    if cutoff_i == state.cutoff_unix_ns {
        if existing_job.is_some() {
            return Err(AdmissionError::CorruptState(
                "compact retention job exists at a completed cutoff",
            ));
        }
        let minimum_snapshot_id = ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation);
        transaction.commit()?;
        return Ok((
            RetentionOutcome {
                cutoff_unix_ns: cutoff,
                removed_observations: 0,
                minimum_snapshot_id,
            },
            true,
        ));
    }
    let mut job = match existing_job {
        Some(job) => {
            if job.cutoff_unix_ns != cutoff_i {
                return Err(AdmissionError::Invalid(
                    "a different compact retention cutoff is already in progress",
                ));
            }
            job
        }
        None => CompactRetentionJob {
            cutoff_unix_ns: cutoff_i,
            phase: CompactRetentionPhase::start(),
        },
    };
    let head = receipt_head(&transaction)?;
    let mut removed_this_batch = 0usize;
    let mut completed = false;
    loop {
        let outcome =
            run_compact_retention_phase(&transaction, job.phase.clone(), cutoff_i, head, limit)?;
        removed_this_batch += outcome.removed;
        if outcome.exhausted {
            match outcome.phase.advance() {
                Some(next) => job.phase = next,
                None => {
                    completed = true;
                    break;
                }
            }
        } else {
            job.phase = outcome.phase;
            break;
        }
    }
    let barrier = if completed {
        transaction.execute(
            "DELETE FROM agenturm_store_meta WHERE key = ?1",
            [COMPACT_RETENTION_JOB_KEY],
        )?;
        advance_compact_retention_state(&transaction, state, head, Some(cutoff_i))?
    } else {
        store_compact_retention_job(&transaction, &job)?;
        advance_compact_retention_state(&transaction, state, head, None)?
    };
    transaction.commit()?;
    Ok((
        RetentionOutcome {
            cutoff_unix_ns: cutoff,
            removed_observations: removed_this_batch,
            minimum_snapshot_id: ReadSnapshot::new(barrier as u64, incarnation),
        },
        completed,
    ))
}

/// Runs bounded compact retention batches until the requested cutoff commits.
pub(crate) fn prune_compact_observations_before(
    connection: &mut Connection,
    cutoff: u64,
) -> Result<RetentionOutcome, AdmissionError> {
    let mut removed_observations = 0usize;
    loop {
        let (outcome, completed) = prune_compact_observations_batch_before(
            connection,
            cutoff,
            COMPACT_RETENTION_BATCH_LIMIT,
        )?;
        removed_observations = removed_observations
            .checked_add(outcome.removed_observations)
            .ok_or(AdmissionError::Invalid(
                "removed observation count overflowed",
            ))?;
        if completed {
            return Ok(RetentionOutcome {
                cutoff_unix_ns: cutoff,
                removed_observations,
                minimum_snapshot_id: outcome.minimum_snapshot_id,
            });
        }
    }
}

/// Stores an explicit rollup calendar in compact metadata. The caller owns the
/// transaction and write-admission check.
pub(crate) fn configure_compact_rollup_calendar(
    connection: &mut Connection,
    calendar: &RollupCalendar,
) -> Result<(), AdmissionError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    store_rollup_calendar_in(&transaction, calendar)?;
    transaction.commit()?;
    Ok(())
}

fn record_admitted_locator_in(
    transaction: &Transaction<'_>,
    source_key: SourceKey,
    observation: &StoredObservation,
    sequence: HistorySequence,
    event_digest: [u8; 32],
    state: LocatorState,
) -> Result<(), AdmissionError> {
    let locator = ObservationLocator {
        source_key: source_key.sql_value(),
        session_id: observation.identity.session_id.clone(),
        event_id: observation.event_id.clone(),
        revision: observation.revision,
        history_sequence: u64::try_from(sequence.get())
            .map_err(|_| AdmissionError::CorruptState("history sequence is negative"))?,
        event_digest,
        operation_id: observation.identity.operation_id.clone(),
        observed_at_unix_ns: observation.observed_at_unix_ns,
        worker_id: observation.identity.worker_id.clone(),
        turn_id: observation.identity.turn_id.clone(),
        state,
    };
    evidence_locator::insert_locator_in(transaction, &locator)?;
    Ok(())
}

fn map_work_summary_admission_error(
    error: crate::work_summary::WorkSummaryError,
) -> AdmissionError {
    match error {
        crate::work_summary::WorkSummaryError::Sqlite(error) => AdmissionError::Sqlite(error),
        _ => AdmissionError::CorruptState("work-summary refresh failed"),
    }
}

impl Display for AdmissionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid compact admission: {message}"),
            Self::RequestConflict => {
                formatter.write_str("request ID was reused with a different batch digest or source")
            }
            Self::StaleCursor => formatter.write_str("source cursor is stale"),
            Self::EventConflict { event_id } => {
                write!(
                    formatter,
                    "event ID was reused with different content: {event_id}"
                )
            }
            Self::CorruptState(message) => write!(formatter, "corrupt compact state: {message}"),
            Self::InjectedFailure => formatter.write_str("injected admission failure"),
            Self::ExpiredHistorySnapshot {
                minimum_snapshot_id,
            } => {
                write!(formatter, "history snapshot expired: {minimum_snapshot_id}")
            }
            Self::SnapshotReplaced => {
                formatter.write_str("history snapshot belongs to another history")
            }
            Self::Receipt(error) => Display::fmt(error, formatter),
            Self::Kind(error) => Display::fmt(error, formatter),
            Self::Sqlite(error) => Display::fmt(error, formatter),
            Self::Serialization(error) => Display::fmt(error, formatter),
            Self::ReplayIndex(error) => Display::fmt(error, formatter),
            Self::Locator(error) => Display::fmt(error, formatter),
            Self::Rollup(error) => write!(formatter, "rollup update failed: {error}"),
        }
    }
}

impl std::error::Error for AdmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Receipt(error) => Some(error),
            Self::Kind(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::Serialization(error) => Some(error),
            Self::ReplayIndex(error) => Some(error),
            Self::Locator(error) => Some(error),
            _ => None,
        }
    }
}

impl From<RollupError> for AdmissionError {
    fn from(error: RollupError) -> Self {
        Self::Rollup(error)
    }
}

impl From<rusqlite::Error> for AdmissionError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<serde_json::Error> for AdmissionError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<KindCodeError> for AdmissionError {
    fn from(error: KindCodeError) -> Self {
        Self::Kind(error)
    }
}

impl From<ReceiptError> for AdmissionError {
    fn from(error: ReceiptError) -> Self {
        match error {
            ReceiptError::ReceiptConflict => Self::RequestConflict,
            ReceiptError::EventConflict { event_id } => Self::EventConflict { event_id },
            ReceiptError::MissingHistoryBatch { .. } => {
                Self::CorruptState("receipt has no history batch")
            }
            ReceiptError::InvalidBatch(_) => Self::Invalid("invalid compact admission batch"),
            ReceiptError::InvalidTimestamp(_) => Self::Invalid("timestamp is invalid or negative"),
            ReceiptError::InvalidEventCount(_) => Self::Invalid("event count is invalid"),
            other => Self::Receipt(other),
        }
    }
}

impl From<ReplayIndexError> for AdmissionError {
    fn from(error: ReplayIndexError) -> Self {
        match error {
            ReplayIndexError::EventConflict { event_id } => Self::EventConflict { event_id },
            other => Self::ReplayIndex(other),
        }
    }
}

impl From<EvidenceLocatorError> for AdmissionError {
    fn from(error: EvidenceLocatorError) -> Self {
        Self::Locator(error)
    }
}

fn map_identity(error: IdentityError) -> AdmissionError {
    match error {
        IdentityError::InvalidSourceId => AdmissionError::Invalid("source ID"),
        IdentityError::InvalidSessionId => AdmissionError::Invalid("session ID"),
        IdentityError::Sqlite(error) => AdmissionError::Sqlite(error),
        IdentityError::UnknownSourceKey
        | IdentityError::UnknownSessionKey
        | IdentityError::CorruptStoredIdentity
        | IdentityError::InvalidSchema
        | IdentityError::InvalidBackfillRows
        | IdentityError::MeasurementUnavailable => {
            AdmissionError::CorruptState("stored identity dictionary is invalid")
        }
    }
}

fn map_batch_error(error: StoreError) -> AdmissionError {
    match error {
        StoreError::Invalid(message) => AdmissionError::Invalid(message),
        StoreError::RequestConflict => AdmissionError::RequestConflict,
        StoreError::StaleCursor => AdmissionError::StaleCursor,
        StoreError::EventConflict { event_id } => AdmissionError::EventConflict { event_id },
        StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        StoreError::SnapshotReplaced => AdmissionError::SnapshotReplaced,
        StoreError::Sqlite(error) => AdmissionError::Sqlite(error),
        StoreError::Serialization(error) => AdmissionError::Serialization(error),
        _ => AdmissionError::Invalid("invalid observation batch"),
    }
}

fn corrupt_identity() -> AdmissionError {
    AdmissionError::CorruptState("stored identity dictionary value is corrupt")
}

fn validate_identifier(
    value: &str,
    max_bytes: usize,
    label: &'static str,
) -> Result<(), AdmissionError> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
    {
        return Err(AdmissionError::Invalid(label));
    }
    Ok(())
}

/// Creates the compact candidate schema atomically: C02 identity dictionaries,
/// shared C03 receipt/history/retired tables, then C05 compact observations and
/// projection/state tables in one write transaction.
pub(crate) fn create_schema(connection: &Connection) -> Result<(), AdmissionError> {
    connection.execute_batch("PRAGMA foreign_keys = ON;")?;
    let transaction = connection.unchecked_transaction()?;
    v2_identity::create_schema(&transaction).map_err(map_identity)?;
    v2_receipts::install_schema(&transaction)?;
    // C03's fragment includes its wide observation placeholder; the compact
    // observation table below replaces it inside this same atomic transaction.
    transaction.execute_batch("DROP TABLE agenturm_observations;")?;
    transaction.execute_batch(SCHEMA_FRAGMENT)?;
    transaction.execute(
        "INSERT INTO agenturm_retention_state
            (singleton, cutoff_unix_ns, snapshot_offset, minimum_snapshot_id)
         VALUES (1, 0, 0, 0)",
        [],
    )?;
    transaction.execute(
        "INSERT INTO agenturm_request_index_state
            (singleton, ready, ready_from, legacy_watermark, position, end_position)
         VALUES (1, 1, 0, 0, NULL, NULL)",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}

/// Validates exact C02/C03/C04 contracts, compact schema SQL definitions and
/// required initialization rows. Any altered column, type, nullability,
/// default, check, foreign key or index definition is rejected.
pub(crate) fn validate_schema(connection: &Connection) -> Result<(), AdmissionError> {
    validate_schema_for_format(connection, true)
}

pub(crate) fn validate_schema_for_format(
    connection: &Connection,
    has_telemetry_payload_table: bool,
) -> Result<(), AdmissionError> {
    v2_identity::validate_schema(connection).map_err(map_identity)?;
    for (kind, name, expected) in SCHEMA_OBJECTS
        .iter()
        .chain(C03_RECEIPT_SCHEMA_OBJECTS)
        .filter(|(_, name, _)| {
            has_telemetry_payload_table || *name != "agenturm_telemetry_payloads"
        })
    {
        let sql: Option<String> = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2",
                params![kind, name],
                |row| row.get(0),
            )
            .optional()?;
        if sql.as_deref() != Some(*expected) {
            return Err(AdmissionError::CorruptState(
                "compact admission schema definition is invalid",
            ));
        }
    }
    let retention_rows: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_retention_state WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    let request_state_rows: i64 = connection.query_row(
        "SELECT COUNT(*) FROM agenturm_request_index_state WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    if retention_rows != 1 || request_state_rows != 1 {
        return Err(AdmissionError::CorruptState(
            "compact admission state is not initialized",
        ));
    }
    Ok(())
}

fn batch_admission_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .unwrap_or(0)
}

fn observation_age_time(
    observation: &StoredObservation,
    observed_at: i64,
    admitted_at: i64,
) -> i64 {
    if observed_at == 0
        && observation.revision == 0
        && observation.identity.scope == StoredScope::Session
        && observation.identity.turn_id.is_none()
        && observation.identity.operation_id.is_none()
        && matches!(
            &observation.kind,
            ObservationKind::Activity { category } if category == "session_discovered"
        )
    {
        admitted_at
    } else {
        observed_at
    }
}

/// Private telemetry admitted with a compact batch. The caller must pass the
/// same binding and records that the legacy Store telemetry API validates.
#[derive(Clone, Copy)]
pub(crate) enum CompactTelemetryAdmission<'a> {
    Spans(&'a TelemetryBinding, &'a [TelemetryPayloadRecord]),
    Logs(&'a TelemetryLogTextBinding, &'a [TelemetryPayloadRecord]),
}

struct CompactEncodedPayload {
    digest: Sha256Digest,
    json: String,
}

impl CompactEncodedPayload {
    fn new(domain: &[u8], payload: &impl Serialize) -> Result<Self, AdmissionError> {
        let json = serde_json::to_string(payload)?;
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(json.as_bytes());
        Ok(Self {
            digest: Sha256Digest::from_array(hash.finalize().into()),
            json,
        })
    }

    fn verify_replay(
        &self,
        connection: &Connection,
        source_key: Option<SourceKey>,
        event_id: &str,
    ) -> Result<(), AdmissionError> {
        let Some(source_key) = source_key else {
            return Err(AdmissionError::RequestConflict);
        };
        let matches: bool = connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM agenturm_telemetry_payloads
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = 0
                   AND payload_digest = ?3
             )",
            params![source_key.sql_value(), event_id, self.digest],
            |row| row.get(0),
        )?;
        if matches {
            Ok(())
        } else {
            Err(AdmissionError::RequestConflict)
        }
    }

    fn insert(
        &self,
        connection: &Connection,
        source_key: SourceKey,
        sequence: HistorySequence,
        event_id: &str,
        retained: bool,
    ) -> Result<(), AdmissionError> {
        connection.execute(
            "INSERT INTO agenturm_telemetry_payloads
                (source_key, event_id, revision, history_sequence, payload_digest, payload_json)
             VALUES (?1, ?2, 0, ?3, ?4, ?5)",
            params![
                source_key.sql_value(),
                event_id,
                sequence.get(),
                self.digest,
                retained.then_some(&self.json)
            ],
        )?;
        Ok(())
    }
}

fn compact_payload_text_bytes(text: &str) -> Result<usize, AdmissionError> {
    if text.len() > MAX_TELEMETRY_PAYLOAD_TEXT_BYTES
        || !bounded_text_preview(text.to_owned(), MAX_TELEMETRY_PAYLOAD_TEXT_BYTES)
            .is_ok_and(|clean| clean == text)
    {
        return Err(AdmissionError::Invalid(
            "telemetry payload text was withheld",
        ));
    }
    Ok(text.len())
}

fn valid_compact_log_event(event_id: &str) -> bool {
    event_id
        .strip_prefix("otlp-error-log:")
        .is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn prepare_compact_payloads(
    batch: &ObservationBatch,
    admission: Option<CompactTelemetryAdmission<'_>>,
) -> Result<BTreeMap<String, CompactEncodedPayload>, AdmissionError> {
    let Some(admission) = admission else {
        return Ok(BTreeMap::new());
    };
    let mut payloads = BTreeMap::new();
    match admission {
        CompactTelemetryAdmission::Spans(binding, records) => {
            binding.grant_scope().map_err(map_batch_error)?;
            if binding.source_id.as_str() != batch.source_id
                || records.len() > batch.observations.len()
            {
                return Err(AdmissionError::Invalid(
                    "telemetry payload admission has an invalid source or count",
                ));
            }
            let spans = batch
                .observations
                .iter()
                .filter_map(|row| match &row.kind {
                    ObservationKind::TraceSpan(span)
                        if row.revision == 0
                            && row.identity.operation_id.is_none()
                            && row.event_id
                                == format!("otlp:{}:{}", span.trace_id, span.span_id)
                            && span.target_source_id.as_deref()
                                == binding.native_source_id.as_ref().map(ExtensionId::as_str) =>
                    {
                        Some(row.event_id.as_str())
                    }
                    _ => None,
                })
                .collect::<std::collections::BTreeSet<_>>();
            let mut bytes = 0usize;
            for record in records {
                bytes = bytes
                    .checked_add(record.payload.validate().map_err(map_batch_error)?)
                    .ok_or(AdmissionError::Invalid(
                        "telemetry payload batch size overflowed",
                    ))?;
                if bytes > MAX_TELEMETRY_PAYLOAD_BATCH_BYTES
                    || !spans.contains(record.event_id.as_str())
                {
                    return Err(AdmissionError::Invalid(
                        "telemetry payload exceeds the batch scope or size",
                    ));
                }
                let encoded =
                    CompactEncodedPayload::new(b"agenturm-telemetry-payload/1\0", &record.payload)?;
                if payloads.insert(record.event_id.clone(), encoded).is_some() {
                    return Err(AdmissionError::Invalid(
                        "telemetry payload span occurs more than once",
                    ));
                }
            }
        }
        CompactTelemetryAdmission::Logs(binding, records) => {
            binding.grant_scope().map_err(map_batch_error)?;
            if binding.source_id.as_str() != batch.source_id
                || records.len() > batch.observations.len().min(MAX_OTLP_BATCH_SPANS)
                || batch.observations.iter().any(|row| {
                    !matches!(
                        row.kind,
                        ObservationKind::OtlpErrorLog(_) | ObservationKind::OtlpActivityLog(_)
                    )
                })
            {
                return Err(AdmissionError::Invalid(
                    "telemetry log admission has an invalid source, count, or evidence kind",
                ));
            }
            let events = batch
                .observations
                .iter()
                .filter_map(|row| {
                    if row.revision != 0 || row.identity.operation_id.is_some() {
                        return None;
                    }
                    let target = match &row.kind {
                        ObservationKind::OtlpErrorLog(log)
                            if log.is_valid_at(row.observed_at_unix_ns)
                                && log.matches_event(&row.event_id) =>
                        {
                            log.target_source_id.as_deref()
                        }
                        _ => return None,
                    };
                    (target == binding.native_source()).then_some(row.event_id.as_str())
                })
                .collect::<std::collections::BTreeSet<_>>();
            let mut bytes = 0usize;
            for record in records {
                let (Some(text), None) = (&record.payload.input, &record.payload.output) else {
                    return Err(AdmissionError::Invalid(
                        "telemetry log needs scalar input text",
                    ));
                };
                bytes = bytes.checked_add(compact_payload_text_bytes(text)?).ok_or(
                    AdmissionError::Invalid("telemetry log text batch size overflowed"),
                )?;
                if !(1..=MAX_TELEMETRY_PAYLOAD_TEXT_BYTES).contains(&text.len())
                    || !valid_compact_log_event(&record.event_id)
                    || bytes > MAX_TELEMETRY_PAYLOAD_BATCH_BYTES
                    || !events.contains(record.event_id.as_str())
                {
                    return Err(AdmissionError::Invalid(
                        "telemetry log text exceeds the batch scope or size",
                    ));
                }
                let payload = TelemetryLogText { text: text.clone() };
                let encoded =
                    CompactEncodedPayload::new(b"agenturm-telemetry-log-text/1\0", &payload)?;
                if payloads.insert(record.event_id.clone(), encoded).is_some() {
                    return Err(AdmissionError::Invalid(
                        "telemetry log text occurs more than once",
                    ));
                }
            }
        }
    }
    Ok(payloads)
}

fn receipt_head(connection: &Connection) -> Result<i64, AdmissionError> {
    let history: i64 = connection.query_row(
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches",
        [],
        |row| row.get(0),
    )?;
    let eval_exists: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_schema
             WHERE type = 'table' AND name = 'agenturm_eval_detail_admissions'
         )",
        [],
        |row| row.get(0),
    )?;
    let eval = if eval_exists {
        connection.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_eval_detail_admissions",
            [],
            |row| row.get::<_, i64>(0),
        )?
    } else {
        0
    };
    let head = history.max(eval);
    if head < 0 {
        return Err(AdmissionError::CorruptState(
            "history receipt head is invalid",
        ));
    }
    Ok(head)
}

fn snapshot_id(receipt_sequence: i64, offset: i64) -> Result<i64, AdmissionError> {
    receipt_sequence
        .checked_add(offset)
        .ok_or(AdmissionError::Invalid("history snapshot ID is exhausted"))
}

/// Allocates one explicit history batch sequence past the global snapshot
/// watermark domain, validating the retention offset for overflow.
pub(crate) fn allocate_history_sequence(
    connection: &Connection,
) -> Result<HistorySequence, AdmissionError> {
    let next = receipt_head(connection)?
        .checked_add(1)
        .ok_or(AdmissionError::Invalid("history snapshot ID is exhausted"))?;
    let retention = read_retention_state(connection)?;
    snapshot_id(next, retention.snapshot_offset)?;
    HistorySequence::new(next).map_err(AdmissionError::from)
}

#[derive(Clone, Copy, Debug)]
struct RetentionState {
    cutoff_unix_ns: i64,
    snapshot_offset: i64,
    minimum_snapshot_id: i64,
}

fn read_retention_state(connection: &Connection) -> Result<RetentionState, AdmissionError> {
    connection
        .query_row(
            "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
             FROM agenturm_retention_state WHERE singleton = 1",
            [],
            |row| {
                Ok(RetentionState {
                    cutoff_unix_ns: row.get(0)?,
                    snapshot_offset: row.get(1)?,
                    minimum_snapshot_id: row.get(2)?,
                })
            },
        )
        .optional()?
        .ok_or(AdmissionError::CorruptState(
            "retention state is not initialized",
        ))
}

fn purge_expired_compact_telemetry_text(
    connection: &Connection,
    cutoff_unix_ns: i64,
) -> Result<(), AdmissionError> {
    connection.execute(
        "UPDATE agenturm_telemetry_payloads AS payload SET payload_json = NULL
         WHERE payload.payload_json IS NOT NULL
           AND EXISTS (
               SELECT 1 FROM agenturm_observations AS observation
               WHERE observation.source_key = payload.source_key
                 AND observation.event_id = payload.event_id
                 AND observation.revision = payload.revision
                 AND observation.observed_at_unix_ns < ?1
           )",
        [cutoff_unix_ns],
    )?;
    Ok(())
}

fn read_incarnation(connection: &Connection) -> Result<Option<ReadIncarnation>, AdmissionError> {
    let value: Option<String> = connection
        .query_row(
            "SELECT CASE WHEN typeof(value) = 'text' AND length(CAST(value AS BLOB)) = 32
                          THEN value ELSE '' END
             FROM agenturm_store_meta WHERE key = 'read_incarnation'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| {
            value
                .parse::<ReadIncarnation>()
                .map_err(|_| AdmissionError::Invalid("history read incarnation is invalid"))
        })
        .transpose()
}

fn with_read_fence<T>(
    connection: &Connection,
    read: impl FnOnce(&Connection) -> Result<T, AdmissionError>,
) -> Result<T, AdmissionError> {
    if connection.is_autocommit() {
        let transaction = connection.unchecked_transaction()?;
        read(&transaction)
    } else {
        read(connection)
    }
}

fn resolve_compact_snapshot_in(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64), AdmissionError> {
    let incarnation = read_incarnation(connection)?;
    if requested.is_some_and(|id| id.incarnation() != incarnation) {
        return Err(AdmissionError::SnapshotReplaced);
    }
    let state = read_retention_state(connection)?;
    let newest = snapshot_id(receipt_head(connection)?, state.snapshot_offset)?;
    let selected = requested
        .map(|snapshot| {
            i64::try_from(snapshot.watermark())
                .map_err(|_| AdmissionError::Invalid("query snapshot ID is invalid"))
        })
        .transpose()?
        .unwrap_or(newest);
    if selected > newest {
        return Err(AdmissionError::Invalid(
            "query snapshot ID is from the future",
        ));
    }
    if selected < state.minimum_snapshot_id {
        return Err(AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id: ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation),
        });
    }
    let watermark = selected - state.snapshot_offset;
    Ok((ReadSnapshot::new(selected as u64, incarnation), watermark))
}

/// Resolves a requested or current snapshot exactly like the baseline receipt
/// watermark plus retention offset, failing closed on expired/replaced/future
/// tokens. Resolution runs inside one read fence.
pub(crate) fn resolve_compact_snapshot(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64), AdmissionError> {
    with_read_fence(connection, |connection| {
        resolve_compact_snapshot_in(connection, requested)
    })
}

fn prior_event_digest(
    connection: &Transaction<'_>,
    source_key: Option<SourceKey>,
    source_id: &str,
    event_id: &str,
    revision: u32,
    use_replay_index: bool,
    use_locator_ledger: bool,
) -> Result<Option<Sha256Digest>, AdmissionError> {
    if let Some(source_key) = source_key {
        let compact: Option<Sha256Digest> = connection
            .query_row(
                "SELECT event_digest FROM agenturm_observations
                 WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
                params![source_key.sql_value(), event_id, i64::from(revision)],
                |row| row.get(0),
            )
            .optional()?;
        if compact.is_some() {
            return Ok(compact);
        }
        if use_locator_ledger {
            let locator_scope: Option<(Option<String>, Option<String>, Option<String>)> = connection
                .query_row(
                    "SELECT session_id, worker_id, turn_id FROM agenturm_v4_observation_locators
                     WHERE source_key = ?1 AND event_id = ?2 COLLATE BINARY AND revision = ?3
                     LIMIT 1",
                    params![source_key.sql_value(), event_id, i64::from(revision)],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((locator_session_id, locator_worker_id, locator_turn_id)) = locator_scope {
                let locator = evidence_locator::lookup_locator_in(
                    connection,
                    source_key.sql_value(),
                    locator_session_id.as_deref(),
                    event_id,
                    revision,
                    None,
                    locator_worker_id.as_deref(),
                    locator_turn_id.as_deref(),
                )?
                .ok_or(AdmissionError::CorruptState(
                    "exact v4 observation locator disappeared during replay lookup",
                ))?;
                match locator.state {
                    LocatorState::Archive { .. } => {
                        return Ok(Some(Sha256Digest::from_array(locator.event_digest)));
                    }
                    LocatorState::Hot => {
                        return Err(EvidenceLocatorError::CorruptState(
                            "hot locator has no retained observation row",
                        )
                        .into());
                    }
                    LocatorState::Retired => {}
                }
            }
        }
    }
    let retired: Option<Sha256Digest> = connection
        .query_row(
            "SELECT event_digest FROM agenturm_retired_observations
             WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_id, event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    let prior = if retired.is_none() && use_replay_index {
        replay_index::prior_event_digest_in(connection, source_id, event_id, revision)
            .map(|digest| digest.map(Sha256Digest::from_array))
            .map_err(AdmissionError::from)?
    } else {
        retired
    };
    Ok(prior)
}

fn needs_content_proof(observation: &StoredObservation) -> bool {
    matches!(
        &observation.kind,
        ObservationKind::Message { role } if role == "user"
    ) || matches!(
        &observation.kind,
        ObservationKind::Tool { category, .. } if category == "shell"
    ) || matches!(
        &observation.kind,
        ObservationKind::McpCall { .. }
            | ObservationKind::FileEdit(_)
            | ObservationKind::FileChange(_)
    )
}

fn needs_request_index(observation: &StoredObservation) -> bool {
    observation.revision > 0
        || matches!(
            &observation.kind,
            ObservationKind::NativeRequest(_)
                | ObservationKind::PermissionDecision(_)
                | ObservationKind::Lifecycle { .. }
        )
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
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
    Some(format!("v2:{}:", fields[..6].join(":")))
}

fn sqlite_receipt_proof(native: &str, skip: usize) -> Option<String> {
    let fields: Vec<_> = native.split(':').skip(skip).collect();
    if !(1..=CONTENT_PROOF_MAX_FIELDS).contains(&fields.len())
        || fields.iter().any(|value| !valid_digest(value))
    {
        return None;
    }
    Some(format!("oc4:{}", fields.join(":")))
}

fn record_content_cursor_proof(
    connection: &Connection,
    request_id: &str,
    cursor: &str,
) -> Result<(), AdmissionError> {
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

#[derive(Default)]
struct SessionDelta {
    count: i64,
    timestamp: i64,
}

type RawIndexRow = (
    String,
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    String,
    i64,
    Option<i64>,
);

#[derive(Debug, Eq, PartialEq)]
struct IndexedRequest {
    revision: u32,
    timestamp: i64,
    turn_id: Option<String>,
    worker_id: Option<String>,
    kind: String,
    reason: String,
    request_id: Option<String>,
}

fn decode_source_identity(
    connection: &Connection,
    stored_key: i64,
    bytes: Vec<u8>,
) -> Result<(SourceKey, String), AdmissionError> {
    let value = String::from_utf8(bytes).map_err(|_| corrupt_identity())?;
    v2_identity::validate_source_id(&value).map_err(|_| corrupt_identity())?;
    let key = v2_identity::lookup_source(connection, &value)
        .map_err(map_identity)?
        .ok_or_else(corrupt_identity)?;
    if key.sql_value() != stored_key {
        return Err(corrupt_identity());
    }
    let reverse = v2_identity::source_id(connection, key).map_err(map_identity)?;
    if reverse != value {
        return Err(corrupt_identity());
    }
    Ok((key, reverse))
}

fn decode_session_identity(
    connection: &Connection,
    source_key: SourceKey,
    stored_key: Option<i64>,
    bytes: Option<Vec<u8>>,
) -> Result<Option<String>, AdmissionError> {
    match (stored_key, bytes) {
        (None, None) => Ok(None),
        (Some(stored_key), Some(bytes)) => {
            let value = String::from_utf8(bytes).map_err(|_| corrupt_identity())?;
            v2_identity::validate_session_id(&value).map_err(|_| corrupt_identity())?;
            let key = v2_identity::lookup_session(connection, source_key, &value)
                .map_err(map_identity)?
                .ok_or_else(corrupt_identity)?;
            if key.sql_value() != stored_key {
                return Err(corrupt_identity());
            }
            let reverse =
                v2_identity::session_id(connection, source_key, key).map_err(map_identity)?;
            if reverse != value {
                return Err(corrupt_identity());
            }
            Ok(Some(reverse))
        }
        _ => Err(corrupt_identity()),
    }
}

fn affected_request_sessions(
    connection: &Connection,
    source_key: SourceKey,
    event_ids: &[String],
) -> Result<Vec<String>, AdmissionError> {
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let events_json = serde_json::to_string(event_ids)?;
    let mut statement = connection.prepare(
        "SELECT DISTINCT o.session_key, ss.session_id
         FROM json_each(?2) AS event
         CROSS JOIN agenturm_observations AS o
         JOIN agenturm_v2_session_keys AS ss
           ON ss.session_key = o.session_key AND ss.source_key = o.source_key
         WHERE o.source_key = ?1 AND o.event_id = event.value
           AND o.scope = 'session' AND o.session_key IS NOT NULL
           AND o.kind_code IN (?3, ?4, ?5)
         ORDER BY ss.session_id",
    )?;
    let raw = statement
        .query_map(
            params![
                source_key.sql_value(),
                events_json,
                v2_kind::KIND_CODE_LIFECYCLE,
                v2_kind::KIND_CODE_NATIVE_REQUEST,
                v2_kind::KIND_CODE_PERMISSION_DECISION
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut sessions = Vec::with_capacity(raw.len());
    for (key, bytes) in raw {
        let session = decode_session_identity(connection, source_key, Some(key), Some(bytes))?
            .ok_or_else(corrupt_identity)?;
        if !sessions.contains(&session) {
            sessions.push(session);
        }
    }
    sessions.sort();
    Ok(sessions)
}

fn read_request_index_observations(
    connection: &Connection,
    source_key: SourceKey,
    session_key: i64,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<Vec<KernelObservation>, AdmissionError> {
    let harness_id = ExtensionId::parse(source_id)
        .map_err(|_| AdmissionError::CorruptState("stored source ID is invalid"))?;
    let page_limit = i64::try_from(REQUEST_INDEX_PAGE_ROWS)
        .map_err(|_| AdmissionError::Invalid("request index page limit is invalid"))?;
    let transition_kinds = [
        v2_kind::KIND_CODE_LIFECYCLE,
        v2_kind::KIND_CODE_NATIVE_REQUEST,
        v2_kind::KIND_CODE_PERMISSION_DECISION,
    ];
    let select_columns = "SELECT o.event_id, o.revision, o.worker_id, o.turn_id,
                o.operation_id, o.observed_at_unix_ns, o.kind_json,
                o.kind_code, o.state_code
         FROM agenturm_observations AS o
         WHERE o.source_key = ?1 AND o.session_key = ?2
           AND o.history_sequence <= ?3 AND o.scope = 'session'
           AND o.kind_code IN (?4, ?5, ?6)
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations AS correction
               WHERE correction.source_key = o.source_key
                 AND correction.event_id = o.event_id
                 AND correction.revision > o.revision
                 AND correction.history_sequence <= ?3
           )
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations AS retired
               WHERE retired.source_id = ?7
                 AND retired.event_id = o.event_id
                 AND retired.revision > o.revision
           )";
    let mut observations = Vec::new();
    let mut before: Option<(i64, String, i64)> = None;
    loop {
        let mut raw_rows: Vec<RawIndexRow> = Vec::new();
        if let Some((before_time, before_event, before_revision)) = before.take() {
            let sql = format!(
                "{select_columns}
                 AND (o.observed_at_unix_ns, o.event_id, o.revision) < (?8, ?9, ?10)
                 ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                 LIMIT ?11"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(
                params![
                    source_key.sql_value(),
                    session_key,
                    sequence,
                    transition_kinds[0],
                    transition_kinds[1],
                    transition_kinds[2],
                    source_id,
                    before_time,
                    before_event,
                    before_revision,
                    page_limit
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
                    ))
                },
            )?;
            for row in rows {
                raw_rows.push(row?);
            }
        } else {
            let sql = format!(
                "{select_columns}
                 ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                 LIMIT ?8"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(
                params![
                    source_key.sql_value(),
                    session_key,
                    sequence,
                    transition_kinds[0],
                    transition_kinds[1],
                    transition_kinds[2],
                    source_id,
                    page_limit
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
                    ))
                },
            )?;
            for row in rows {
                raw_rows.push(row?);
            }
        }
        let row_count = raw_rows.len();
        let mut last_key = None;
        for (
            event_id,
            revision,
            worker_id,
            turn_id,
            operation_id,
            observed_at,
            kind_json,
            kind_code,
            state_code,
        ) in raw_rows
        {
            let kind = v2_kind::decode_kind_fields(kind_code, state_code, &kind_json)?;
            let revision = u32::try_from(revision)
                .map_err(|_| AdmissionError::CorruptState("stored revision is invalid"))?;
            let observed_at_u64 = u64::try_from(observed_at)
                .map_err(|_| AdmissionError::CorruptState("stored timestamp is invalid"))?;
            observations.push(KernelObservation {
                harness_id: harness_id.clone(),
                event_id: event_id.clone(),
                revision,
                identity: KernelObservationIdentity {
                    scope: KernelObservationScope::Session,
                    session_id: Some(session_id.to_owned()),
                    worker_id,
                    turn_id,
                    operation_id,
                },
                observed_at_unix_ns: observed_at_u64,
                kind,
            });
            last_key = Some((observed_at, event_id, i64::from(revision)));
        }
        if row_count < REQUEST_INDEX_PAGE_ROWS {
            break;
        }
        before = last_key;
        if before.is_none() {
            break;
        }
    }
    Ok(observations)
}

fn rebuild_request_index_session(
    connection: &Connection,
    source_key: SourceKey,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<(), AdmissionError> {
    let session_key = v2_identity::lookup_session(connection, source_key, session_id)
        .map_err(map_identity)?
        .ok_or_else(|| AdmissionError::CorruptState("affected session key is missing"))?;
    let observations = read_request_index_observations(
        connection,
        source_key,
        session_key.sql_value(),
        source_id,
        session_id,
        sequence,
    )?;
    let mut next = BTreeMap::new();
    for row in super::request_projection::pending_requests(&observations) {
        let indexed = IndexedRequest {
            revision: row.revision,
            timestamp: i64::try_from(row.timestamp)
                .map_err(|_| AdmissionError::Invalid("request timestamp exceeds SQLite INTEGER"))?,
            turn_id: row.owner.turn_id,
            worker_id: row.owner.worker_id,
            kind: row.kind.as_str().to_owned(),
            reason: row.reason.to_owned(),
            request_id: row.request_id,
        };
        next.insert(row.event_id, indexed);
    }
    let current = connection
        .prepare(
            "SELECT event_id, revision, observed_at_unix_ns, turn_id, worker_id,
                    kind, reason, request_id, valid_from
             FROM agenturm_request_index
             WHERE source_id = ?1 AND session_id = ?2 AND valid_until IS NULL",
        )?
        .query_map(params![source_id, session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                IndexedRequest {
                    revision: row.get(1)?,
                    timestamp: row.get(2)?,
                    turn_id: row.get(3)?,
                    worker_id: row.get(4)?,
                    kind: row.get(5)?,
                    reason: row.get(6)?,
                    request_id: row.get(7)?,
                },
                row.get::<_, i64>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (event, row, start) in current {
        if next.get(&event) == Some(&row) {
            next.remove(&event);
            continue;
        }
        if start == sequence {
            connection
                .prepare(
                    "DELETE FROM agenturm_request_index
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start])?;
        } else {
            connection
                .prepare(
                    "UPDATE agenturm_request_index SET valid_until = ?5
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start, sequence])?;
        }
    }
    for (event, row) in next {
        connection
            .prepare(
                "INSERT INTO agenturm_request_index
                    (source_id, session_id, event_id, revision, observed_at_unix_ns,
                     turn_id, worker_id, kind, reason, request_id, valid_from)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?
            .execute(params![
                source_id,
                session_id,
                event,
                row.revision,
                row.timestamp,
                row.turn_id,
                row.worker_id,
                row.kind,
                row.reason,
                row.request_id,
                sequence
            ])?;
    }
    Ok(())
}

struct PreparedObservation<'a> {
    observation: &'a StoredObservation,
    event_digest: Sha256Digest,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
    timestamp: i64,
    retained: bool,
    duplicate: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ObservationWriteOrder {
    Batch,
    #[cfg(test)]
    SessionIndexLocality,
}

enum CompactCommitOutcome {
    Committed {
        sequence: HistorySequence,
        inserted: usize,
    },
    Replay {
        sequence: Option<HistorySequence>,
    },
}

impl CompactCommitOutcome {
    fn into_admission(self) -> Result<AdmissionOutcome, AdmissionError> {
        match self {
            Self::Committed { sequence, inserted } => {
                Ok(AdmissionOutcome::Committed { sequence, inserted })
            }
            Self::Replay {
                sequence: Some(sequence),
            } => Ok(AdmissionOutcome::Replay { sequence }),
            Self::Replay { sequence: None } => Err(AdmissionError::CorruptState(
                "cursor replay has no batch receipt sequence",
            )),
        }
    }

    fn into_commit(self) -> crate::CommitOutcome {
        match self {
            Self::Committed { inserted, .. } => crate::CommitOutcome::Committed { inserted },
            Self::Replay { .. } => crate::CommitOutcome::Replay,
        }
    }
}

/// Atomically admits one validated observation batch inside a caller-owned
/// Immediate write transaction. On any error the caller must roll back (or
/// drop) the transaction; the top-level `admit_compact_batch` does so.
pub(crate) fn admit_compact_batch_in(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_in_with_order(transaction, batch, ObservationWriteOrder::Batch)
}

#[cfg(test)]
pub(crate) fn admit_compact_batch_in_session_locality(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_in_with_order(
        transaction,
        batch,
        ObservationWriteOrder::SessionIndexLocality,
    )
}

fn admit_compact_batch_in_with_order(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
    write_order: ObservationWriteOrder,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_in_with_order_and_format(transaction, batch, write_order, true)
}

fn admit_compact_batch_in_with_order_and_format(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
    write_order: ObservationWriteOrder,
    has_telemetry_payload_table: bool,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_in_with_policy(
        transaction,
        batch,
        &BTreeMap::new(),
        false,
        false,
        write_order,
        CompactAdmissionFeatures {
            telemetry_payload_table: has_telemetry_payload_table,
            replay_index: false,
            locator_ledger: false,
            rollups: false,
        },
    )?
    .into_admission()
}

fn admit_compact_batch_in_with_policy(
    transaction: &Transaction<'_>,
    batch: &ObservationBatch,
    payloads: &BTreeMap<String, CompactEncodedPayload>,
    telemetry_admission: bool,
    push_export: bool,
    write_order: ObservationWriteOrder,
    features: CompactAdmissionFeatures,
) -> Result<CompactCommitOutcome, AdmissionError> {
    let validated = ObservationBatch::new_deterministic(
        batch.source_id.clone(),
        batch.expected_cursor.clone(),
        batch.next_cursor.clone(),
        batch.observations.clone(),
    )
    .map_err(map_batch_error)?;
    validate_identifier(&batch.request_id, MAX_REQUEST_ID_BYTES, "request ID")?;
    let digest = v2_receipts::batch_digest(
        &batch.source_id,
        batch.expected_cursor.as_deref(),
        &batch.next_cursor,
        &batch.observations,
        |observation| (observation.event_id.as_str(), observation.revision),
    )?;
    if digest.to_legacy_hex() != validated.request_id {
        return Err(AdmissionError::CorruptState(
            "canonical batch digest contract mismatch",
        ));
    }
    let existing_source_key =
        v2_identity::lookup_source(transaction, &batch.source_id).map_err(map_identity)?;
    let retention = read_retention_state(transaction)?;
    if features.telemetry_payload_table {
        purge_expired_compact_telemetry_text(transaction, retention.cutoff_unix_ns)?;
    }
    if let Some(existing) = v2_receipts::receipt_for_request(transaction, &batch.request_id)? {
        if existing.source_id == batch.source_id && existing.batch_digest == digest {
            let sequence =
                v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?
                    .ok_or(AdmissionError::CorruptState("receipt has no history batch"))?;
            for event_id in payloads.keys() {
                payloads[event_id].verify_replay(transaction, existing_source_key, event_id)?;
            }
            return Ok(CompactCommitOutcome::Replay {
                sequence: Some(sequence),
            });
        }
        return Err(AdmissionError::RequestConflict);
    }
    if v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?.is_some() {
        return Err(AdmissionError::CorruptState(
            "history batch exists without receipt",
        ));
    }
    let current_cursor: Option<String> = transaction
        .query_row(
            "SELECT cursor FROM agenturm_source_state WHERE source_id = ?1",
            [&batch.source_id],
            |row| row.get(0),
        )
        .optional()?;
    if current_cursor != batch.expected_cursor {
        return Err(AdmissionError::StaleCursor);
    }
    let admitted_at = batch_admission_time();
    let mut prepared = Vec::with_capacity(batch.observations.len());
    for observation in &batch.observations {
        let event_digest = v2_receipts::event_digest(&batch.source_id, observation)?;
        let kind_json = serde_json::to_string(&observation.kind)?;
        let encoded = v2_kind::encode_kind_json(&kind_json)?;
        if encoded.payload_json != kind_json {
            return Err(AdmissionError::CorruptState(
                "observation kind payload changed during validation",
            ));
        }
        let timestamp = i64::try_from(observation.observed_at_unix_ns)
            .map_err(|_| AdmissionError::Invalid("timestamp exceeds SQLite INTEGER"))?;
        if features.replay_index
            && replay_index::has_newer_retired_revision_in(
                transaction,
                &batch.source_id,
                &observation.event_id,
                observation.revision,
            )?
        {
            return Err(AdmissionError::EventConflict {
                event_id: observation.event_id.clone(),
            });
        }
        let duplicate = match prior_event_digest(
            transaction,
            existing_source_key,
            &batch.source_id,
            &observation.event_id,
            observation.revision,
            features.replay_index,
            features.locator_ledger,
        )? {
            Some(prior) => {
                if prior == event_digest {
                    true
                } else {
                    return Err(AdmissionError::EventConflict {
                        event_id: observation.event_id.clone(),
                    });
                }
            }
            None => false,
        };
        if duplicate && let Some(payload) = payloads.get(&observation.event_id) {
            payload.verify_replay(transaction, existing_source_key, &observation.event_id)?;
        }
        let retained = !duplicate
            && observation_age_time(observation, timestamp, admitted_at)
                >= retention.cutoff_unix_ns;
        prepared.push(PreparedObservation {
            observation,
            event_digest,
            kind_json,
            kind_code: encoded.kind_code,
            state_code: encoded.state_code,
            timestamp,
            retained,
            duplicate,
        });
    }

    let has_new_event = prepared.iter().any(|item| !item.duplicate);
    if telemetry_admission
        && !payloads.is_empty()
        && current_cursor.as_deref() == Some(batch.next_cursor.as_str())
        && has_new_event
    {
        return Err(AdmissionError::RequestConflict);
    }
    if (telemetry_admission
        && !payloads.is_empty()
        && current_cursor.as_deref() == Some(batch.next_cursor.as_str()))
        || (push_export && !has_new_event)
    {
        return Ok(CompactCommitOutcome::Replay { sequence: None });
    }

    let event_count = i64::try_from(batch.observations.len())
        .map_err(|_| AdmissionError::Invalid("event count exceeds SQLite INTEGER"))?;
    let receipt = ReceiptRecord::new(
        batch.request_id.clone(),
        batch.source_id.clone(),
        digest,
        event_count,
    )?;
    if v2_receipts::record_receipt(transaction, &receipt)? == RecordOutcome::Replay {
        let sequence = v2_receipts::history_sequence_for_request(transaction, &batch.request_id)?
            .ok_or(AdmissionError::CorruptState("receipt has no history batch"))?;
        return Ok(CompactCommitOutcome::Replay {
            sequence: Some(sequence),
        });
    }
    let sequence = allocate_history_sequence(transaction)?;
    v2_receipts::record_history_batch_with_sequence(
        transaction,
        &batch.request_id,
        sequence,
        admitted_at,
    )?;

    let rollup_calendar = if features.rollups {
        Some(load_rollup_calendar_in(transaction)?)
    } else {
        None
    };
    let rollup_cutoff = u64::try_from(retention.cutoff_unix_ns)
        .map_err(|_| AdmissionError::CorruptState("retention cutoff is invalid"))?;
    let mut span_targets = BTreeMap::new();
    if features.rollups {
        for observation in &batch.observations {
            if let ObservationKind::TraceSpan(span) = &observation.kind
                && let Some(target_source_id) = &span.target_source_id
            {
                span_targets.insert(
                    (span.trace_id.clone(), span.span_id.clone()),
                    target_source_id.clone(),
                );
            }
        }
    }

    let mut source_key = existing_source_key;
    #[cfg(test)]
    let mut prepared_order = (0..prepared.len()).collect::<Vec<_>>();
    #[cfg(not(test))]
    let prepared_order = 0..prepared.len();
    #[cfg(test)]
    let mut preinterned_session_keys = vec![None; prepared.len()];
    #[cfg(not(test))]
    let _ = write_order;
    #[cfg(test)]
    if write_order == ObservationWriteOrder::SessionIndexLocality {
        if prepared.iter().any(|item| {
            item.duplicate
                || !item.retained
                || item.observation.identity.scope != StoredScope::Session
        }) {
            return Err(AdmissionError::Invalid(
                "session-index locality experiment requires retained unique session rows",
            ));
        }

        // Allocate dictionary keys in producer order, then reorder only the
        // observation writes by the existing C07/C08 session-index key.
        if source_key.is_none() {
            source_key = Some(
                v2_identity::intern_source(transaction, &batch.source_id).map_err(map_identity)?,
            );
        }
        let source_key = source_key.expect("source key was interned");
        for (index, item) in prepared.iter().enumerate() {
            let session_id = item.observation.identity.session_id.as_deref().ok_or(
                AdmissionError::CorruptState("session scope requires a session ID"),
            )?;
            preinterned_session_keys[index] = Some(
                v2_identity::intern_session(transaction, source_key, session_id)
                    .map_err(map_identity)?,
            );
        }
        prepared_order.sort_unstable_by(|left, right| {
            let left_item = &prepared[*left];
            let right_item = &prepared[*right];
            (
                preinterned_session_keys[*left]
                    .expect("locality mode pre-interns every session")
                    .sql_value(),
                left_item.timestamp,
                left_item.observation.event_id.as_str(),
                left_item.observation.revision,
            )
                .cmp(&(
                    preinterned_session_keys[*right]
                        .expect("locality mode pre-interns every session")
                        .sql_value(),
                    right_item.timestamp,
                    right_item.observation.event_id.as_str(),
                    right_item.observation.revision,
                ))
        });
    }
    let mut inserted = 0usize;
    let mut deltas = BTreeMap::<String, SessionDelta>::new();
    let mut request_events = Vec::new();
    let mut affected_summary_events = Vec::new();
    let mut retired_events = Vec::new();
    let mut unsequenced_retired_correction = false;
    for prepared_index in prepared_order {
        let prepared_observation = &prepared[prepared_index];
        if prepared_observation.duplicate {
            continue;
        }
        let observation = prepared_observation.observation;
        if let Some(calendar) = &rollup_calendar {
            apply_usage_rollup_observation_in(
                transaction,
                &batch.source_id,
                observation,
                sequence.get(),
                rollup_cutoff,
                calendar,
                &span_targets,
            )?;
            apply_host_rollup_observation_in(
                transaction,
                &batch.source_id,
                observation,
                sequence.get(),
                rollup_cutoff,
                calendar,
            )?;
        }
        affected_summary_events.push(observation.event_id.clone());
        if needs_request_index(observation) {
            request_events.push(observation.event_id.clone());
        }
        if let Some(payload) = payloads.get(&observation.event_id) {
            if source_key.is_none() {
                source_key = Some(
                    v2_identity::intern_source(transaction, &batch.source_id)
                        .map_err(map_identity)?,
                );
            }
            payload.insert(
                transaction,
                source_key.expect("payload source key was interned"),
                sequence,
                &observation.event_id,
                prepared_observation.retained,
            )?;
        }
        if !prepared_observation.retained {
            if !features.locator_ledger
                && !unsequenced_retired_correction
                && observation.revision > 0
                && let Some(source_key) = existing_source_key
            {
                unsequenced_retired_correction = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agenturm_observations
                      WHERE source_key=?1 AND event_id=?2 AND revision<?3 AND history_sequence<?4)",
                    params![
                        source_key.sql_value(),
                        observation.event_id,
                        observation.revision,
                        sequence.get()
                    ],
                    |row| row.get::<_, bool>(0),
                )?;
            }
            if features.locator_ledger {
                if source_key.is_none() {
                    source_key = Some(
                        v2_identity::intern_source(transaction, &batch.source_id)
                            .map_err(map_identity)?,
                    );
                }
                record_admitted_locator_in(
                    transaction,
                    source_key.expect("v4 retired locator source was interned"),
                    observation,
                    sequence,
                    *prepared_observation.event_digest.as_bytes(),
                    LocatorState::Retired,
                )?;
            }
            if features.replay_index {
                retired_events.push(RetiredEvent {
                    source_id: batch.source_id.clone(),
                    event_id: observation.event_id.clone(),
                    revision: observation.revision,
                    event_digest: *prepared_observation.event_digest.as_bytes(),
                });
                project_latest_retired_revision(
                    transaction,
                    &batch.source_id,
                    &observation.event_id,
                    observation.revision,
                    *prepared_observation.event_digest.as_bytes(),
                )?;
            } else {
                v2_receipts::record_retired_observation(
                    transaction,
                    &batch.source_id,
                    &observation.event_id,
                    observation.revision,
                    prepared_observation.event_digest,
                )?;
            }
            continue;
        }
        if source_key.is_none() {
            source_key = Some(
                v2_identity::intern_source(transaction, &batch.source_id).map_err(map_identity)?,
            );
        }
        let source_key = source_key.expect("source key was interned");
        let (session_key_value, session_id) = match observation.identity.scope {
            StoredScope::Session => {
                let session_id = observation.identity.session_id.as_deref().ok_or(
                    AdmissionError::CorruptState("session scope requires a session ID"),
                )?;
                #[cfg(test)]
                let session_key = match preinterned_session_keys[prepared_index] {
                    Some(session_key) => session_key,
                    None => v2_identity::intern_session(transaction, source_key, session_id)
                        .map_err(map_identity)?,
                };
                #[cfg(not(test))]
                let session_key = v2_identity::intern_session(transaction, source_key, session_id)
                    .map_err(map_identity)?;
                (Some(session_key.sql_value()), Some(session_id))
            }
            StoredScope::Source => (None, None),
        };
        let scope = match observation.identity.scope {
            StoredScope::Source => "source",
            StoredScope::Session => "session",
        };
        if features.locator_ledger {
            record_admitted_locator_in(
                transaction,
                source_key,
                observation,
                sequence,
                *prepared_observation.event_digest.as_bytes(),
                LocatorState::Hot,
            )?;
        }
        transaction.execute(
            "INSERT INTO agenturm_observations
                (source_key, event_id, revision, history_sequence, event_digest,
                 scope, session_key, worker_id, turn_id, operation_id,
                 observed_at_unix_ns, kind_json, kind_code, state_code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                source_key.sql_value(),
                observation.event_id,
                i64::from(observation.revision),
                sequence.get(),
                prepared_observation.event_digest,
                scope,
                session_key_value,
                observation.identity.worker_id,
                observation.identity.turn_id,
                observation.identity.operation_id,
                prepared_observation.timestamp,
                prepared_observation.kind_json,
                prepared_observation.kind_code,
                prepared_observation.state_code,
            ],
        )?;
        if let Some(session_id) = session_id {
            let delta = deltas.entry(session_id.to_owned()).or_default();
            delta.count += 1;
            delta.timestamp = delta.timestamp.max(prepared_observation.timestamp);
        }
        inserted += 1;
    }

    if features.replay_index && !retired_events.is_empty() {
        replay_index::record_retired_events_in(transaction, &retired_events)?;
    }
    if unsequenced_retired_correction {
        advance_compact_retention_state(transaction, retention, sequence.get(), None)?;
    }

    if batch.observations.iter().any(needs_content_proof) {
        record_content_cursor_proof(transaction, &batch.request_id, &batch.next_cursor)?;
    }
    for (session_id, delta) in &deltas {
        transaction.execute(
            "INSERT INTO agenturm_session_summaries
                (source_id, session_id, last_activity_unix_ns, observation_count,
                 latest_sequence)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(source_id, session_id) DO UPDATE SET
                last_activity_unix_ns = max(
                    last_activity_unix_ns, excluded.last_activity_unix_ns
                ),
                observation_count = observation_count + excluded.observation_count,
                latest_sequence = max(latest_sequence, excluded.latest_sequence)",
            params![
                batch.source_id,
                session_id,
                delta.timestamp,
                delta.count,
                sequence.get()
            ],
        )?;
    }
    if !request_events.is_empty()
        && let Some(source_key) = source_key
    {
        for session_id in affected_request_sessions(transaction, source_key, &request_events)? {
            rebuild_request_index_session(
                transaction,
                source_key,
                &batch.source_id,
                &session_id,
                sequence.get(),
            )?;
        }
    }
    crate::work_summary::refresh_work_summaries_for_events_in(
        transaction,
        &batch.source_id,
        &affected_summary_events,
        sequence.get(),
    )
    .map_err(map_work_summary_admission_error)?;
    if let Some(prior) = current_cursor.as_deref()
        && let Some((family, _)) = prior.split_once(':')
        && family.len() <= 16
        && family.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && batch
            .next_cursor
            .split_once(':')
            .is_some_and(|(next, _)| next != family)
    {
        transaction.execute(
            "INSERT OR IGNORE INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
            params![
                format!("retired_source_checkpoint:{family}:{}", batch.source_id),
                prior
            ],
        )?;
    }
    transaction.execute(
        "INSERT INTO agenturm_source_state (source_id, cursor) VALUES (?1, ?2)
         ON CONFLICT(source_id) DO UPDATE SET cursor = excluded.cursor",
        params![batch.source_id, batch.next_cursor],
    )?;
    Ok(CompactCommitOutcome::Committed { sequence, inserted })
}

#[cfg(test)]
pub(crate) mod test_faults {
    use super::AdmissionError;
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub(crate) enum FaultAction {
        #[default]
        None,
        Fail,
        Pause(String),
    }

    #[derive(Clone, Debug, Default)]
    struct FaultPlan {
        before: FaultAction,
        after: FaultAction,
    }

    thread_local! {
        static FAULT_PLAN: RefCell<FaultPlan> = RefCell::new(FaultPlan::default());
    }

    pub(crate) struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            FAULT_PLAN.with(|plan| *plan.borrow_mut() = FaultPlan::default());
        }
    }

    pub(crate) fn with_faults(before: FaultAction, after: FaultAction) -> FaultGuard {
        FAULT_PLAN.with(|plan| {
            *plan.borrow_mut() = FaultPlan { before, after };
        });
        FaultGuard
    }

    fn barrier_exchange(address: &str, phase: &str) -> Result<(), AdmissionError> {
        let mut stream =
            TcpStream::connect(address).map_err(|_| AdmissionError::InjectedFailure)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|_| AdmissionError::InjectedFailure)?;
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|_| AdmissionError::InjectedFailure)?;
        stream
            .write_all(format!("{phase}\n").as_bytes())
            .map_err(|_| AdmissionError::InjectedFailure)?;
        stream
            .flush()
            .map_err(|_| AdmissionError::InjectedFailure)?;
        let mut response = String::new();
        BufReader::new(&mut stream)
            .read_line(&mut response)
            .map_err(|_| AdmissionError::InjectedFailure)?;
        if response.trim() == "release" {
            Ok(())
        } else {
            Err(AdmissionError::InjectedFailure)
        }
    }

    pub(super) fn before_commit() -> Result<(), AdmissionError> {
        match FAULT_PLAN.with(|plan| plan.borrow().before.clone()) {
            FaultAction::None => Ok(()),
            FaultAction::Fail => Err(AdmissionError::InjectedFailure),
            FaultAction::Pause(address) => barrier_exchange(&address, "precommit"),
        }
    }

    pub(super) fn after_commit() -> Result<(), AdmissionError> {
        match FAULT_PLAN.with(|plan| plan.borrow().after.clone()) {
            FaultAction::None => Ok(()),
            FaultAction::Fail => Err(AdmissionError::InjectedFailure),
            FaultAction::Pause(address) => barrier_exchange(&address, "postcommit"),
        }
    }
}

/// Keeps the legacy SQL-visible correction watermark at one latest retired
/// revision per source/event. D06 remains authoritative for exact replay of all
/// revisions; this bounded projection lets existing correction-aware readers
/// suppress older retained observations without decoding replay frames in
/// every query.
fn project_latest_retired_revision(
    transaction: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
    revision: u32,
    digest: [u8; 32],
) -> Result<(), AdmissionError> {
    let revision_sql = i64::from(revision);
    let current: Option<(i64, Vec<u8>)> = transaction
        .query_row(
            "SELECT revision, event_digest
               FROM agenturm_retired_observations
              WHERE source_id = ?1 AND event_id = ?2
              ORDER BY revision DESC
              LIMIT 1",
            params![source_id, event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((current_revision, current_digest)) = current {
        if revision_sql < current_revision {
            return Ok(());
        }
        if revision_sql == current_revision {
            if current_digest.as_slice() != digest {
                return Err(AdmissionError::CorruptState(
                    "retired revision projection disagrees with replay index",
                ));
            }
            return Ok(());
        }
        transaction.execute(
            "DELETE FROM agenturm_retired_observations
              WHERE source_id = ?1 AND event_id = ?2 AND revision < ?3",
            params![source_id, event_id, revision_sql],
        )?;
    }
    transaction.execute(
        "INSERT INTO agenturm_retired_observations
             (source_id, event_id, revision, event_digest)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(source_id, event_id, revision) DO NOTHING",
        params![source_id, event_id, revision_sql, digest.as_slice()],
    )?;
    Ok(())
}

/// Atomically admits one compact batch in an Immediate writer transaction.
///
/// Under unit-test builds compact-specific barriers bracket the commit, and
/// the existing A04 hooks in `v2_fault_tests` remain available to legacy
/// callers. Candidate qualification must use the compact-specific controls.
pub(crate) fn admit_compact_batch(
    connection: &mut Connection,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_with_order(connection, batch, ObservationWriteOrder::Batch)
}

/// Admits C05 evidence without consulting C10-only tables when reopening a
/// format-v1 compact history. Format v2 includes telemetry payload retention.
pub(crate) fn admit_compact_batch_for_format(
    connection: &mut Connection,
    batch: &ObservationBatch,
    has_telemetry_payload_table: bool,
    use_replay_index: bool,
    use_locator_ledger: bool,
    use_rollups: bool,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_collection_with_format(
        connection,
        batch,
        None,
        false,
        ObservationWriteOrder::Batch,
        CompactAdmissionFeatures {
            telemetry_payload_table: has_telemetry_payload_table,
            replay_index: use_replay_index,
            locator_ledger: use_locator_ledger,
            rollups: use_rollups,
        },
    )
    .and_then(CompactCommitOutcome::into_admission)
}

#[cfg(test)]
pub(crate) fn admit_compact_batch_session_locality(
    connection: &mut Connection,
    batch: &ObservationBatch,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_batch_with_order(
        connection,
        batch,
        ObservationWriteOrder::SessionIndexLocality,
    )
}

fn admit_compact_batch_with_order(
    connection: &mut Connection,
    batch: &ObservationBatch,
    write_order: ObservationWriteOrder,
) -> Result<AdmissionOutcome, AdmissionError> {
    admit_compact_collection_with_order(connection, batch, None, false, write_order)?
        .into_admission()
}

/// Compact collection primitive for the typed `CompactStore` wrapper.
///
/// The caller must enforce `CompactStore`'s writer lease, and private storage
/// boundary when `telemetry` is present. Any text disclosure must separately
/// stay inside the current content-grant, history-identity, and compact-snapshot
/// fence. This function performs no V1 writes or fallback.
pub(crate) fn admit_compact_collection_batch(
    connection: &mut Connection,
    batch: &ObservationBatch,
    telemetry: Option<CompactTelemetryAdmission<'_>>,
    push_export: bool,
) -> Result<crate::CommitOutcome, AdmissionError> {
    admit_compact_collection_batch_for_format(
        connection,
        batch,
        telemetry,
        push_export,
        true,
        false,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn admit_compact_collection_batch_for_format(
    connection: &mut Connection,
    batch: &ObservationBatch,
    telemetry: Option<CompactTelemetryAdmission<'_>>,
    push_export: bool,
    has_telemetry_payload_table: bool,
    use_replay_index: bool,
    use_locator_ledger: bool,
    use_rollups: bool,
) -> Result<crate::CommitOutcome, AdmissionError> {
    admit_compact_collection_with_format(
        connection,
        batch,
        telemetry,
        push_export,
        ObservationWriteOrder::Batch,
        CompactAdmissionFeatures {
            telemetry_payload_table: has_telemetry_payload_table,
            replay_index: use_replay_index,
            locator_ledger: use_locator_ledger,
            rollups: use_rollups,
        },
    )
    .map(CompactCommitOutcome::into_commit)
}

fn admit_compact_collection_with_order(
    connection: &mut Connection,
    batch: &ObservationBatch,
    telemetry: Option<CompactTelemetryAdmission<'_>>,
    push_export: bool,
    write_order: ObservationWriteOrder,
) -> Result<CompactCommitOutcome, AdmissionError> {
    admit_compact_collection_with_format(
        connection,
        batch,
        telemetry,
        push_export,
        write_order,
        CompactAdmissionFeatures {
            telemetry_payload_table: true,
            replay_index: false,
            locator_ledger: false,
            rollups: false,
        },
    )
}

fn admit_compact_collection_with_format(
    connection: &mut Connection,
    batch: &ObservationBatch,
    telemetry: Option<CompactTelemetryAdmission<'_>>,
    push_export: bool,
    write_order: ObservationWriteOrder,
    features: CompactAdmissionFeatures,
) -> Result<CompactCommitOutcome, AdmissionError> {
    // Validate and encode private text before opening the writer transaction.
    // Its rows are still inserted only after the receipt/history allocation
    // and inside the same transaction as observations, projections, and cursor.
    let payloads = prepare_compact_payloads(batch, telemetry)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = admit_compact_batch_in_with_policy(
        &transaction,
        batch,
        &payloads,
        telemetry.is_some(),
        push_export,
        write_order,
        features,
    )?;
    #[cfg(test)]
    {
        test_faults::before_commit()?;
        crate::v2_fault_tests::v2_a04_before_commit()
            .map_err(|_| AdmissionError::InjectedFailure)?;
    }
    transaction.commit()?;
    #[cfg(test)]
    {
        crate::v2_fault_tests::v2_a04_after_commit()
            .map_err(|_| AdmissionError::InjectedFailure)?;
        test_faults::after_commit()?;
    }
    Ok(outcome)
}

struct RawCompactObservation {
    source_key: i64,
    session_key: Option<i64>,
    source_bytes: Vec<u8>,
    session_bytes: Option<Vec<u8>>,
    event_id: String,
    revision: i64,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at: i64,
    kind_json: String,
    kind_code: i64,
    state_code: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactObservationPage {
    pub(crate) observations: Vec<(String, StoredObservation)>,
    pub(crate) has_more: bool,
    pub(crate) snapshot_id: ReadSnapshot,
}

/// Bounded V1-style newest observation page at a fenced compact snapshot.
///
/// `before` is the exclusive keyset cursor from a prior page and must carry the
/// same requested snapshot token. Resolution, watermark/turnover checks and the
/// result SELECT run in one read transaction, so concurrent commits or
/// retention changes cannot desynchronize the snapshot token from its rows.
/// External source/session strings and absence semantics are reverse-mapped
/// from the identity dictionaries.
pub(crate) fn query_compact_observations_at_snapshot(
    connection: &Connection,
    snapshot: Option<ReadSnapshot>,
    before: Option<&ObservationPosition>,
    limit: usize,
) -> Result<CompactObservationPage, AdmissionError> {
    if limit == 0 || limit > MAX_DURABLE_SNAPSHOT_OBSERVATIONS {
        return Err(AdmissionError::Invalid("observation page limit is invalid"));
    }
    if let Some(before) = before {
        validate_identifier(
            &before.harness_id,
            v2_identity::SOURCE_ID_MAX_BYTES,
            "harness ID",
        )?;
        ExtensionId::parse(before.harness_id.clone())
            .map_err(|_| AdmissionError::Invalid("harness ID"))?;
        validate_identifier(&before.event_id, MAX_EVENT_ID_BYTES, "event ID")?;
        if before.observed_at_unix_ns > i64::MAX as u64 {
            return Err(AdmissionError::Invalid(
                "query timestamp exceeds SQLite INTEGER",
            ));
        }
        if snapshot != Some(before.snapshot_id) {
            return Err(AdmissionError::Invalid(
                "query cursor snapshot does not match",
            ));
        }
    }
    let read_limit = i64::try_from(limit + 1)
        .map_err(|_| AdmissionError::Invalid("observation page limit is invalid"))?;
    with_read_fence(connection, |connection| {
        let (resolved, watermark) = resolve_compact_snapshot_in(connection, snapshot)?;
        let raw = if let Some(before) = before {
            let mut statement = connection.prepare(
                "SELECT o.source_key, o.session_key, s.source_id, ss.session_id,
                        o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                        o.operation_id, o.observed_at_unix_ns, o.kind_json,
                        o.kind_code, o.state_code
                 FROM agenturm_observations AS o
                 JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
                 JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                 LEFT JOIN agenturm_v2_session_keys AS ss
                   ON ss.session_key = o.session_key AND ss.source_key = o.source_key
                 WHERE h.sequence <= ?1
                   AND (o.observed_at_unix_ns, s.source_id, o.event_id, o.revision)
                       < (?2, ?3, ?4, ?5)
                 ORDER BY o.observed_at_unix_ns DESC, s.source_id DESC,
                          o.event_id DESC, o.revision DESC
                 LIMIT ?6",
            )?;
            let rows = statement.query_map(
                params![
                    watermark,
                    before.observed_at_unix_ns as i64,
                    before.harness_id.as_bytes(),
                    before.event_id,
                    i64::from(before.revision),
                    read_limit
                ],
                raw_compact_observation,
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut statement = connection.prepare(
                "SELECT o.source_key, o.session_key, s.source_id, ss.session_id,
                        o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                        o.operation_id, o.observed_at_unix_ns, o.kind_json,
                        o.kind_code, o.state_code
                 FROM agenturm_observations AS o
                 JOIN agenturm_history_batches AS h ON h.sequence = o.history_sequence
                 JOIN agenturm_v2_source_keys AS s ON s.source_key = o.source_key
                 LEFT JOIN agenturm_v2_session_keys AS ss
                   ON ss.session_key = o.session_key AND ss.source_key = o.source_key
                 WHERE h.sequence <= ?1
                 ORDER BY o.observed_at_unix_ns DESC, s.source_id DESC,
                          o.event_id DESC, o.revision DESC
                 LIMIT ?2",
            )?;
            let rows =
                statement.query_map(params![watermark, read_limit], raw_compact_observation)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let has_more = raw.len() > limit;
        let mut raw = raw;
        raw.truncate(limit);
        raw.reverse();
        let mut rows = Vec::with_capacity(raw.len());
        for row in raw {
            rows.push(decode_compact_observation(connection, row)?);
        }
        Ok(CompactObservationPage {
            observations: rows,
            has_more,
            snapshot_id: resolved,
        })
    })
}

fn raw_compact_observation(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawCompactObservation> {
    Ok(RawCompactObservation {
        source_key: row.get(0)?,
        session_key: row.get(1)?,
        source_bytes: row.get(2)?,
        session_bytes: row.get(3)?,
        event_id: row.get(4)?,
        revision: row.get(5)?,
        scope: row.get(6)?,
        worker_id: row.get(7)?,
        turn_id: row.get(8)?,
        operation_id: row.get(9)?,
        observed_at: row.get(10)?,
        kind_json: row.get(11)?,
        kind_code: row.get(12)?,
        state_code: row.get(13)?,
    })
}

fn decode_compact_observation(
    connection: &Connection,
    row: RawCompactObservation,
) -> Result<(String, StoredObservation), AdmissionError> {
    let (source_key, source_id) =
        decode_source_identity(connection, row.source_key, row.source_bytes)?;
    let session_id =
        decode_session_identity(connection, source_key, row.session_key, row.session_bytes)?;
    let scope = match row.scope.as_str() {
        "source" => StoredScope::Source,
        "session" => StoredScope::Session,
        _ => return Err(AdmissionError::CorruptState("unknown observation scope")),
    };
    if (scope == StoredScope::Session) != session_id.is_some() {
        return Err(AdmissionError::CorruptState(
            "stored observation scope does not match session identity",
        ));
    }
    let revision = u32::try_from(row.revision)
        .map_err(|_| AdmissionError::CorruptState("stored revision is invalid"))?;
    let observed_at = u64::try_from(row.observed_at)
        .map_err(|_| AdmissionError::CorruptState("stored timestamp is invalid"))?;
    let _ = v2_kind::decode_kind_fields(row.kind_code, row.state_code, &row.kind_json)?;
    let kind: ObservationKind = serde_json::from_str(&row.kind_json)?;
    Ok((
        source_id,
        StoredObservation {
            event_id: row.event_id,
            revision,
            identity: ObservationIdentity {
                scope,
                session_id,
                worker_id: row.worker_id,
                turn_id: row.turn_id,
                operation_id: row.operation_id,
            },
            observed_at_unix_ns: observed_at,
            kind,
        },
    ))
}

/// Compact observation equivalent of the C03 external request lookup.
pub(crate) fn compact_observation_reference(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<ObservationReference>, AdmissionError> {
    let Some(source_key) =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity)?
    else {
        return Ok(None);
    };
    let sequence: Option<HistorySequence> = connection
        .query_row(
            "SELECT history_sequence FROM agenturm_observations
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_key.sql_value(), event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sequence) = sequence else {
        return Ok(None);
    };
    let request_id = v2_receipts::request_id_for_sequence(connection, sequence)?.ok_or(
        AdmissionError::CorruptState("observation references a missing history batch"),
    )?;
    Ok(Some(ObservationReference {
        history_sequence: sequence,
        request_id,
    }))
}

/// Reads a compact observation's exact 32-byte digest by external identity.
pub(crate) fn compact_observation_digest(
    connection: &Connection,
    source_id: &str,
    event_id: &str,
    revision: u32,
) -> Result<Option<Sha256Digest>, AdmissionError> {
    let Some(source_key) =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity)?
    else {
        return Ok(None);
    };
    Ok(connection
        .query_row(
            "SELECT event_digest FROM agenturm_observations
             WHERE source_key = ?1 AND event_id = ?2 AND revision = ?3",
            params![source_key.sql_value(), event_id, i64::from(revision)],
            |row| row.get(0),
        )
        .optional()?)
}

/// Reads a source's external opaque cursor (checkpoint) for API parity.
pub(crate) fn compact_source_cursor(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<String>, AdmissionError> {
    v2_identity::validate_source_id(source_id).map_err(map_identity)?;
    Ok(connection
        .query_row(
            "SELECT cursor FROM agenturm_source_state WHERE source_id = ?1",
            [source_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
#[path = "v2_c05_tests.rs"]
mod c05_tests;

#[cfg(test)]
#[path = "v2_admission_telemetry_tests.rs"]
mod telemetry_tests;

#[cfg(test)]
#[path = "v2_d05_replay_archive.rs"]
mod d05_replay_archive_tests;
