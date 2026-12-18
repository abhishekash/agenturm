//! Compact secondary indexes for the opt-in Storage V2 observation layout.
//!
//! # Candidate-only status and integration obligations
//!
//! This module is intentionally a crate-private candidate implementation. It
//! is not wired into `Store::open`, schema-36 candidate validation, migration
//! finalization or production history reads. The orchestrator must register
//! the module, invoke [`install_indexes`] from the compact schema transaction,
//! validate the resulting definitions with [`validate_indexes`], and replace
//! the V1 wide secondary index definitions in schema 36 with these compact
//! definitions.
//!
//! # Index map
//!
//! Required observation reads map to narrow, code/key-based SQLite indexes:
//!
//! * time: `agenturm_observations_by_time` orders by observed time and stable
//!   identity columns using the internal source key. Global pages that must
//!   order equal timestamps by the external source string resolve the source
//!   dictionary in external byte order and merge bounded per-source seeks; key
//!   allocation order is never used as external event order.
//! * source-time: `agenturm_observations_by_source_time` seeks one internal
//!   source key and exactly orders by time/event/revision.
//! * session-time: `agenturm_observations_by_session` is the compact C05 index
//!   over the internal session key; a single equality session seek scans it in
//!   reverse for descending time/event/revision order.
//! * sparse kind access: partial indexes use the stable C04 `kind_code`
//!   values and internal source/session keys instead of JSON kind extraction
//!   and repeated external identity strings. They cover session facts, worker
//!   lifecycles, possible source gaps, trace projections, MCP calls, usage,
//!   metric series/descriptors and evaluation trace lookups. Payload fields
//!   that are part of an existing lookup contract (metric series id and trace
//!   id) remain extracted expressions, while source, batch and kind keys stay
//!   compact internal values.
//!
//! All ordered keyset pages reuse the existing [`ObservationPosition`] cursor
//! contract: `(observed_at_unix_ns, harness_id, event_id, revision)` exclusive
//! descending key plus the caller's snapshot token. Tie handling is bounded:
//! each source stream is read with `LIMIT limit + 1`, never by expanding an
//! unbounded equal-timestamp group, and no query relies on implicit rowid
//! ordering.

#![allow(dead_code)]

use super::v2_identity::{self, IdentityError};
use agenturm_kernel::{ExtensionId, ObservationPosition, ReadSnapshot};
use rusqlite::{Connection, OptionalExtension, params};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fmt::{self, Display, Formatter};

/// Maximum durable page accepted by the ordering helper, matching the kernel.
const MAX_PAGE_LIMIT: usize = agenturm_kernel::MAX_DURABLE_SNAPSHOT_OBSERVATIONS;

/// One compact secondary index owned by this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct IndexDefinition {
    pub(crate) name: &'static str,
    pub(crate) access: &'static str,
    pub(crate) sql: &'static str,
}

pub(crate) const BY_TIME_INDEX_NAME: &str = "agenturm_observations_by_time";
pub(crate) const BY_SOURCE_TIME_INDEX_NAME: &str = "agenturm_observations_by_source_time";
pub(crate) const BY_SESSION_INDEX_NAME: &str = "agenturm_observations_by_session";
pub(crate) const SESSION_FACTS_INDEX_NAME: &str = "agenturm_session_facts_by_kind";
pub(crate) const TRACE_INDEX_NAME: &str = "agenturm_trace_observations_by_source_time";
pub(crate) const MCP_INDEX_NAME: &str = "agenturm_mcp_observations_by_source_time";
pub(crate) const WORKER_LIFECYCLE_INDEX_NAME: &str = "agenturm_worker_lifecycles_by_session";
pub(crate) const SOURCE_GAP_INDEX_NAME: &str = "agenturm_source_gaps";
pub(crate) const USAGE_INDEX_NAME: &str = "agenturm_usage_history_by_source_time";
pub(crate) const METRIC_POINTS_INDEX_NAME: &str = "agenturm_metric_series_points";
pub(crate) const METRIC_DESCRIPTOR_INDEX_NAME: &str = "agenturm_metric_descriptions_by_series";
pub(crate) const TRACE_LOOKUP_INDEX_NAME: &str = "agenturm_observations_by_trace";

pub(crate) const INDEX_NAMES: &[&str] = &[
    BY_TIME_INDEX_NAME,
    BY_SOURCE_TIME_INDEX_NAME,
    BY_SESSION_INDEX_NAME,
    SESSION_FACTS_INDEX_NAME,
    TRACE_INDEX_NAME,
    MCP_INDEX_NAME,
    WORKER_LIFECYCLE_INDEX_NAME,
    SOURCE_GAP_INDEX_NAME,
    USAGE_INDEX_NAME,
    METRIC_POINTS_INDEX_NAME,
    METRIC_DESCRIPTOR_INDEX_NAME,
    TRACE_LOOKUP_INDEX_NAME,
];

// The session index definition is byte-for-byte identical to the C05 compact
// index already installed by `v2_admission::create_schema`, so a migrated
// candidate does not need to drop and rebuild it. The other definitions
// intentionally replace the wide V1 secondary indexes with compact widths:
// internal source/session integer keys and stable C04 kind codes.
const BY_TIME_SQL: &str = "CREATE INDEX agenturm_observations_by_time
    ON agenturm_observations (observed_at_unix_ns DESC, source_key DESC, event_id DESC, revision DESC)";
const BY_SOURCE_TIME_SQL: &str = "CREATE INDEX agenturm_observations_by_source_time
    ON agenturm_observations (source_key, observed_at_unix_ns DESC, event_id DESC, revision DESC)";
const BY_SESSION_SQL: &str = "CREATE INDEX agenturm_observations_by_session
    ON agenturm_observations (session_key, observed_at_unix_ns, event_id, revision)";
// Stable C04 codes: 9 lifecycle, 19 relationship. The partial predicate is
// literal so SQLite can match the sparse query predicate without JSON work.
const SESSION_FACTS_SQL: &str = "CREATE INDEX agenturm_session_facts_by_kind
    ON agenturm_observations (session_key, observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE kind_code IN (9, 19)";
// Stable C04 codes: 23 span_token_usage, 25 trace_progress, 26 trace_span.
const TRACE_SQL: &str = "CREATE INDEX agenturm_trace_observations_by_source_time
    ON agenturm_observations (source_key, observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE kind_code IN (23, 25, 26)";
// Stable C04 code: 10 mcp_call.
const MCP_SQL: &str = "CREATE INDEX agenturm_mcp_observations_by_source_time
    ON agenturm_observations (source_key, observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE kind_code = 10";
// Stable C04 code: 9 lifecycle. Worker-bound lifecycle rows only.
const WORKER_LIFECYCLE_INDEX_SQL: &str = "CREATE INDEX agenturm_worker_lifecycles_by_session
    ON agenturm_observations (session_key, worker_id, turn_id, observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE worker_id IS NOT NULL AND kind_code = 9";
// Stable C04 code: 4 diagnostic. Sparse source-scoped possible gap records.
const SOURCE_GAP_INDEX_SQL: &str = "CREATE INDEX agenturm_source_gaps
    ON agenturm_observations (source_key, history_sequence)
    WHERE scope = 'source' AND kind_code = 4
      AND json_extract(kind_json, '$.code') = 'possible_source_gap'";
// Stable C04 codes: 23 span_token_usage, 28 usage.
const USAGE_SQL: &str = "CREATE INDEX agenturm_usage_history_by_source_time
    ON agenturm_observations (source_key, observed_at_unix_ns DESC, event_id DESC, revision DESC)
    WHERE kind_code IN (23, 28)";
// Stable C04 code: 13 metric_point. Series id is payload data; source and
// kind remain internal keys/codes and the historical sequence replaces the
// repeated external request string on descriptor lookups.
const METRIC_POINTS_INDEX_SQL: &str = "CREATE INDEX agenturm_metric_series_points
    ON agenturm_observations (source_key, json_extract(kind_json, '$.series.id'), observed_at_unix_ns DESC, event_id DESC)
    WHERE kind_code = 13";
// Stable C04 code: 12 metric_descriptor.
const METRIC_DESCRIPTOR_INDEX_SQL: &str = "CREATE INDEX agenturm_metric_descriptions_by_series
    ON agenturm_observations (source_key, json_extract(kind_json, '$.series_id'), history_sequence)
    WHERE kind_code = 12";
// Stable C04 code: 26 trace_span.
const TRACE_LOOKUP_INDEX_SQL: &str = "CREATE INDEX agenturm_observations_by_trace
    ON agenturm_observations (source_key, json_extract(kind_json, '$.trace_id'))
    WHERE scope = 'session' AND kind_code = 26";

pub(crate) const INDEXES: [IndexDefinition; 12] = [
    IndexDefinition {
        name: BY_TIME_INDEX_NAME,
        access: "time",
        sql: BY_TIME_SQL,
    },
    IndexDefinition {
        name: BY_SOURCE_TIME_INDEX_NAME,
        access: "source-time",
        sql: BY_SOURCE_TIME_SQL,
    },
    IndexDefinition {
        name: BY_SESSION_INDEX_NAME,
        access: "session-time",
        sql: BY_SESSION_SQL,
    },
    IndexDefinition {
        name: SESSION_FACTS_INDEX_NAME,
        access: "sparse-kind:lifecycle+relationship",
        sql: SESSION_FACTS_SQL,
    },
    IndexDefinition {
        name: TRACE_INDEX_NAME,
        access: "sparse-kind:trace",
        sql: TRACE_SQL,
    },
    IndexDefinition {
        name: MCP_INDEX_NAME,
        access: "sparse-kind:mcp",
        sql: MCP_SQL,
    },
    IndexDefinition {
        name: WORKER_LIFECYCLE_INDEX_NAME,
        access: "sparse-kind:worker-lifecycle",
        sql: WORKER_LIFECYCLE_INDEX_SQL,
    },
    IndexDefinition {
        name: SOURCE_GAP_INDEX_NAME,
        access: "sparse-kind:source-gap",
        sql: SOURCE_GAP_INDEX_SQL,
    },
    IndexDefinition {
        name: USAGE_INDEX_NAME,
        access: "sparse-kind:usage",
        sql: USAGE_SQL,
    },
    IndexDefinition {
        name: METRIC_POINTS_INDEX_NAME,
        access: "sparse-kind:metric-point",
        sql: METRIC_POINTS_INDEX_SQL,
    },
    IndexDefinition {
        name: METRIC_DESCRIPTOR_INDEX_NAME,
        access: "sparse-kind:metric-descriptor",
        sql: METRIC_DESCRIPTOR_INDEX_SQL,
    },
    IndexDefinition {
        name: TRACE_LOOKUP_INDEX_NAME,
        access: "sparse-kind:trace-lookup",
        sql: TRACE_LOOKUP_INDEX_SQL,
    },
];

#[derive(Debug)]
pub(crate) enum IndexError {
    Invalid(&'static str),
    Corrupt(&'static str),
    MissingIndex(&'static str),
    DriftedIndex(&'static str),
    MeasurementUnavailable,
    Sqlite(rusqlite::Error),
}

impl Display for IndexError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "invalid compact index request: {message}"),
            Self::Corrupt(message) => write!(formatter, "corrupt compact index state: {message}"),
            Self::MissingIndex(name) => write!(formatter, "compact index is missing: {name}"),
            Self::DriftedIndex(name) => write!(formatter, "compact index drifted: {name}"),
            Self::MeasurementUnavailable => {
                formatter.write_str("SQLite dbstat measurement is unavailable")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for IndexError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for IndexError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

fn map_identity(error: IdentityError) -> IndexError {
    match error {
        IdentityError::InvalidSourceId => IndexError::Invalid("source ID"),
        IdentityError::InvalidSessionId => IndexError::Invalid("session ID"),
        IdentityError::Sqlite(error) => IndexError::Sqlite(error),
        _ => IndexError::Corrupt("stored identity dictionary is invalid"),
    }
}

fn existing_index_sql(connection: &Connection, name: &str) -> Result<Option<String>, IndexError> {
    Ok(connection
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE type = 'index' AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()?)
}

/// Validates every compact secondary index definition exactly.
pub(crate) fn validate_indexes(connection: &Connection) -> Result<(), IndexError> {
    for definition in INDEXES {
        match existing_index_sql(connection, definition.name)? {
            Some(sql) if sql == definition.sql => {}
            Some(_) => return Err(IndexError::DriftedIndex(definition.name)),
            None => return Err(IndexError::MissingIndex(definition.name)),
        }
    }
    Ok(())
}

/// Installs missing indexes and repairs drifted ones in one atomic transaction.
///
/// When `connection` is already inside a caller-owned transaction the work
/// stays in that transaction and the caller owns commit/rollback. Already
/// exact indexes are skipped without DDL, so a resumed installation only pays
/// bounded work for missing or drifted definitions.
pub(crate) fn install_indexes(connection: &Connection) -> Result<(), IndexError> {
    if connection.is_autocommit() {
        let transaction = connection.unchecked_transaction()?;
        install_indexes_in(&transaction)?;
        transaction.commit()?;
        Ok(())
    } else {
        install_indexes_in(connection)
    }
}

pub(crate) fn install_indexes_in(connection: &Connection) -> Result<(), IndexError> {
    for definition in INDEXES {
        match existing_index_sql(connection, definition.name)? {
            Some(sql) if sql == definition.sql => {}
            Some(_) => {
                connection.execute_batch(&format!("DROP INDEX {}", definition.name))?;
                connection.execute_batch(definition.sql)?;
            }
            None => connection.execute_batch(definition.sql)?,
        }
    }
    validate_indexes(connection)
}

/// Atomically rebuilds every compact secondary index from the compact rows.
///
/// Existing definitions are dropped and recreated inside one transaction, so
/// an interruption rolls back to the previous complete index set and readers
/// on another WAL connection keep their snapshot.
pub(crate) fn rebuild_indexes(connection: &Connection) -> Result<(), IndexError> {
    if connection.is_autocommit() {
        let transaction = connection.unchecked_transaction()?;
        rebuild_indexes_in(&transaction)?;
        transaction.commit()?;
        Ok(())
    } else {
        rebuild_indexes_in(connection)
    }
}

fn rebuild_indexes_in(connection: &Connection) -> Result<(), IndexError> {
    for definition in INDEXES {
        let exists: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'index' AND name = ?1",
            [definition.name],
            |row| row.get(0),
        )?;
        if exists > 0 {
            connection.execute_batch(&format!("DROP INDEX {}", definition.name))?;
        }
        connection.execute_batch(definition.sql)?;
    }
    validate_indexes(connection)
}

/// A02-style measured page attribution for the compact observation table and
/// every index attached to it. All byte counts come from SQLite `dbstat`;
/// unavailable accounting fails explicitly instead of reporting zero.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObservationStorageMeasurement {
    pub(crate) page_size: u64,
    pub(crate) page_count: u64,
    pub(crate) free_pages: u64,
    pub(crate) observation_table_bytes: u64,
    /// All indexes on `agenturm_observations`, including SQLite autoindexes.
    pub(crate) index_bytes: BTreeMap<String, u64>,
    /// Sum of explicitly named secondary indexes (autoindexes excluded).
    pub(crate) secondary_index_bytes: u64,
    /// Sum of every index attached to the observation table.
    pub(crate) all_index_bytes: u64,
    pub(crate) dbstat_total_bytes: u64,
}

fn nonnegative(value: i64) -> Result<u64, IndexError> {
    u64::try_from(value).map_err(|_| IndexError::Corrupt("negative SQLite page accounting"))
}

fn map_dbstat_error(error: rusqlite::Error) -> IndexError {
    let unavailable = match &error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => {
            message.contains("no such table: dbstat")
                || message.contains("no such module: dbstat")
                || (message.contains("no such vtab") && message.contains("dbstat"))
        }
        _ => false,
    };
    if unavailable {
        IndexError::MeasurementUnavailable
    } else {
        IndexError::Sqlite(error)
    }
}

/// Measures SQLite page bytes for the observation table and every index on
/// it, keeping raw used pages separate from freelist pages.
pub(crate) fn measure_observation_storage(
    connection: &Connection,
) -> Result<ObservationStorageMeasurement, IndexError> {
    let page_size =
        nonnegative(connection.pragma_query_value(None, "page_size", |row| row.get(0))?)?;
    let page_count =
        nonnegative(connection.pragma_query_value(None, "page_count", |row| row.get(0))?)?;
    let free_pages =
        nonnegative(connection.pragma_query_value(None, "freelist_count", |row| row.get(0))?)?;
    if page_size == 0 || page_count < free_pages {
        return Err(IndexError::Corrupt("invalid SQLite page accounting"));
    }
    let dbstat_total_bytes = connection
        .query_row("SELECT COALESCE(SUM(pgsize), 0) FROM dbstat", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(map_dbstat_error)
        .and_then(nonnegative)?;
    let allocation = page_count
        .checked_mul(page_size)
        .ok_or(IndexError::Corrupt("SQLite page accounting overflow"))?;
    if dbstat_total_bytes > allocation {
        return Err(IndexError::Corrupt(
            "dbstat bytes exceed allocated database pages",
        ));
    }
    let mut statement = connection
        .prepare(
            "SELECT d.name, COALESCE(SUM(d.pgsize), 0)
             FROM dbstat AS d
             LEFT JOIN sqlite_schema AS s ON s.name = d.name
             WHERE d.name = 'agenturm_observations'
                OR (s.type = 'index' AND s.tbl_name = 'agenturm_observations')
             GROUP BY d.name
             ORDER BY d.name",
        )
        .map_err(map_dbstat_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(map_dbstat_error)?;
    let mut observation_table_bytes = 0u64;
    let mut index_bytes = BTreeMap::new();
    for row in rows {
        let (name, bytes) = row.map_err(map_dbstat_error)?;
        let bytes = nonnegative(bytes)?;
        if name == "agenturm_observations" {
            observation_table_bytes = bytes;
        } else {
            index_bytes.insert(name, bytes);
        }
    }
    let mut all_index_bytes = 0u64;
    let mut secondary_index_bytes = 0u64;
    for (name, bytes) in &index_bytes {
        all_index_bytes = all_index_bytes
            .checked_add(*bytes)
            .ok_or(IndexError::Corrupt("index accounting overflow"))?;
        if !name.starts_with("sqlite_autoindex_") {
            secondary_index_bytes = secondary_index_bytes
                .checked_add(*bytes)
                .ok_or(IndexError::Corrupt("secondary index accounting overflow"))?;
        }
    }
    let attributed = observation_table_bytes
        .checked_add(all_index_bytes)
        .ok_or(IndexError::Corrupt("observation accounting overflow"))?;
    if attributed > dbstat_total_bytes {
        return Err(IndexError::Corrupt(
            "observation attribution exceeds dbstat total",
        ));
    }
    Ok(ObservationStorageMeasurement {
        page_size,
        page_count,
        free_pages,
        observation_table_bytes,
        index_bytes,
        secondary_index_bytes,
        all_index_bytes,
        dbstat_total_bytes,
    })
}

/// Validates definitions and measures every defined compact secondary index.
pub(crate) fn measure_index_storage(
    connection: &Connection,
) -> Result<ObservationStorageMeasurement, IndexError> {
    validate_indexes(connection)?;
    let measurement = measure_observation_storage(connection)?;
    for name in INDEX_NAMES {
        if !measurement.index_bytes.contains_key(*name) {
            return Err(IndexError::MissingIndex(name));
        }
    }
    Ok(measurement)
}

/// SQL for ordered source dictionary traversal (external source byte order).
pub(crate) const SOURCES_ORDERED_SQL: &str =
    "SELECT source_key, source_id FROM agenturm_v2_source_keys ORDER BY source_id DESC";

/// Source-scoped page without a cursor. Parameters: source_key, watermark,
/// limit. Uses `agenturm_observations_by_source_time`.
pub(crate) const SOURCE_PAGE_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence, o.scope, ss.session_id
FROM agenturm_observations AS o
LEFT JOIN agenturm_v2_session_keys AS ss
  ON ss.session_key = o.session_key AND ss.source_key = o.source_key
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?3";

/// Source-scoped page after the exact cursor tuple for the same source.
/// Parameters: source_key, watermark, timestamp, event_id, revision, limit.
pub(crate) const SOURCE_PAGE_CURSOR_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence, o.scope, ss.session_id
FROM agenturm_observations AS o
LEFT JOIN agenturm_v2_session_keys AS ss
  ON ss.session_key = o.session_key AND ss.source_key = o.source_key
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND (o.observed_at_unix_ns, o.event_id, o.revision) < (?3, ?4, ?5)
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?6";

const SOURCE_PAGE_BEFORE_TIME_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence, o.scope, ss.session_id
FROM agenturm_observations AS o
LEFT JOIN agenturm_v2_session_keys AS ss
  ON ss.session_key = o.session_key AND ss.source_key = o.source_key
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND o.observed_at_unix_ns < ?3
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?4";

const SOURCE_PAGE_THROUGH_TIME_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence, o.scope, ss.session_id
FROM agenturm_observations AS o
LEFT JOIN agenturm_v2_session_keys AS ss
  ON ss.session_key = o.session_key AND ss.source_key = o.source_key
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND o.observed_at_unix_ns <= ?3
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?4";

/// Session-scoped page without a cursor. Parameters: session_key, watermark,
/// limit. Uses the existing compact `agenturm_observations_by_session` index
/// in reverse for descending time/event/revision order.
pub(crate) const SESSION_PAGE_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?3";

/// Session-scoped page after the exact cursor tuple for the same source.
/// Parameters: session_key, watermark, timestamp, event_id, revision, limit.
pub(crate) const SESSION_PAGE_CURSOR_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
  AND (o.observed_at_unix_ns, o.event_id, o.revision) < (?3, ?4, ?5)
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?6";

const SESSION_PAGE_BEFORE_TIME_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
  AND o.observed_at_unix_ns < ?3
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?4";

const SESSION_PAGE_THROUGH_TIME_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns, o.kind_code, o.state_code, o.history_sequence
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
  AND o.observed_at_unix_ns <= ?3
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?4";

/// Global newest timestamp boundary probe. Uses `agenturm_observations_by_time`
/// with no temporary sort; retained for time-window and monotonic boundary
/// checks that do not emit source-ordered rows.
pub(crate) const LATEST_TIME_SQL: &str = "SELECT observed_at_unix_ns
FROM agenturm_observations
WHERE history_sequence <= ?1
ORDER BY observed_at_unix_ns DESC
LIMIT 1";

/// Latest lifecycle/relationship facts for one session. Parameters: session_key,
/// watermark, kind_code (9 lifecycle or 19 relationship).
pub(crate) const SESSION_FACT_SQL: &str =
    "SELECT o.kind_json, o.observed_at_unix_ns, o.worker_id, o.turn_id, o.history_sequence
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
  AND o.kind_code IN (9, 19) AND o.kind_code = ?3
  AND (?3 <> 9 OR o.worker_id IS NULL)
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT 2";

/// Worker-bound lifecycle rows for one session. Parameters: session_key,
/// watermark.
pub(crate) const WORKER_LIFECYCLE_SQL: &str =
    "SELECT o.kind_json, o.observed_at_unix_ns, o.worker_id, o.turn_id
FROM agenturm_observations AS o
WHERE o.session_key = ?1 AND o.history_sequence <= ?2
  AND o.worker_id IS NOT NULL AND o.kind_code = 9
ORDER BY o.worker_id, o.turn_id, o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC";

/// Highest visible possible-source-gap history sequence. Parameters:
/// source_key, watermark.
pub(crate) const SOURCE_GAP_SQL: &str = "SELECT COALESCE(MAX(gap.history_sequence), 0)
FROM agenturm_observations AS gap
WHERE gap.source_key = ?1 AND gap.scope = 'source' AND gap.kind_code = 4
  AND json_extract(gap.kind_json, '$.code') = 'possible_source_gap'
  AND gap.history_sequence <= ?2";

/// Source-scoped trace page. Parameters: source_key, watermark, limit.
pub(crate) const TRACE_PAGE_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND o.kind_code IN (23, 25, 26)
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?3";

/// Source-scoped MCP page. Parameters: source_key, watermark, limit.
pub(crate) const MCP_PAGE_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND o.kind_code = 10
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?3";

/// Source-scoped usage window page. Parameters: source_key, watermark,
/// window_start, window_end, limit.
pub(crate) const USAGE_PAGE_SQL: &str = "SELECT o.event_id, o.revision, o.observed_at_unix_ns
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.history_sequence <= ?2
  AND o.kind_code IN (23, 28)
  AND o.observed_at_unix_ns >= ?3 AND o.observed_at_unix_ns < ?4
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
LIMIT ?5";

/// Metric point series page. Parameters: source_key, series_id, watermark,
/// limit. Uses `agenturm_metric_series_points`.
pub(crate) const METRIC_POINTS_SQL: &str = "SELECT o.event_id, o.observed_at_unix_ns
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.kind_code = 13
  AND json_extract(o.kind_json, '$.series.id') = ?2
  AND o.history_sequence <= ?3
ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC
LIMIT ?4";

/// Latest metric descriptor for a series. Parameters: source_key, series_id,
/// watermark. Uses `agenturm_metric_descriptions_by_series`.
pub(crate) const METRIC_DESCRIPTOR_SQL: &str = "SELECT o.kind_json
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.kind_code = 12
  AND json_extract(o.kind_json, '$.series_id') = ?2
  AND o.history_sequence <= ?3
ORDER BY o.history_sequence DESC
LIMIT 1";

/// Retained trace-span existence probe. Parameters: source_key, trace_id.
/// Uses `agenturm_observations_by_trace`.
pub(crate) const TRACE_LOOKUP_SQL: &str = "SELECT o.event_id
FROM agenturm_observations AS o
WHERE o.source_key = ?1 AND o.scope = 'session' AND o.kind_code = 26
  AND json_extract(o.kind_json, '$.trace_id') = ?2
LIMIT 1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactPageRow {
    pub(crate) source_id: String,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) observed_at_unix_ns: u64,
    pub(crate) session_id: Option<String>,
    pub(crate) kind_code: i64,
    pub(crate) state_code: Option<i64>,
    pub(crate) history_sequence: i64,
}

/// One newest bounded page returned oldest-to-newest like the existing
/// observation page contract.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompactPage {
    pub(crate) rows: Vec<CompactPageRow>,
    pub(crate) has_more: bool,
}

impl CompactPage {
    /// Mirrors `ObservationPage::older_position`: the oldest row on a page
    /// with more rows is the next exclusive cursor position.
    pub(crate) fn older_position(&self, snapshot_id: ReadSnapshot) -> Option<ObservationPosition> {
        if !self.has_more {
            return None;
        }
        let row = self.rows.first()?;
        Some(ObservationPosition {
            observed_at_unix_ns: row.observed_at_unix_ns,
            harness_id: row.source_id.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
            snapshot_id,
        })
    }
}

struct SourceStream {
    source_key: i64,
    source_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct MergeItem {
    row: CompactPageRow,
}

impl Ord for MergeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // BinaryHeap pops the greatest item first. Larger timestamp, then
        // larger external source bytes, then larger event bytes, then larger
        // revision is exactly the descending page order.
        self.row
            .observed_at_unix_ns
            .cmp(&other.row.observed_at_unix_ns)
            .then_with(|| {
                self.row
                    .source_id
                    .as_bytes()
                    .cmp(other.row.source_id.as_bytes())
            })
            .then_with(|| {
                self.row
                    .event_id
                    .as_bytes()
                    .cmp(other.row.event_id.as_bytes())
            })
            .then_with(|| self.row.revision.cmp(&other.row.revision))
    }
}

impl PartialOrd for MergeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn validate_request(
    watermark: i64,
    harness_id: Option<&str>,
    session_id: Option<&str>,
    before: Option<&ObservationPosition>,
    limit: usize,
) -> Result<(), IndexError> {
    if watermark < 0 {
        return Err(IndexError::Invalid("snapshot watermark is negative"));
    }
    if !(1..=MAX_PAGE_LIMIT).contains(&limit) {
        return Err(IndexError::Invalid("page limit is invalid"));
    }
    if let Some(source_id) = harness_id {
        v2_identity::validate_source_id(source_id).map_err(map_identity)?;
    }
    if let Some(session_id) = session_id {
        v2_identity::validate_session_id(session_id).map_err(map_identity)?;
    }
    if let Some(before) = before {
        v2_identity::validate_source_id(&before.harness_id).map_err(map_identity)?;
        if before.event_id.is_empty() {
            return Err(IndexError::Invalid("cursor event ID is empty"));
        }
        if before.observed_at_unix_ns > i64::MAX as u64 {
            return Err(IndexError::Invalid(
                "cursor timestamp exceeds SQLite INTEGER",
            ));
        }
    }
    Ok(())
}

fn lookup_source_key(connection: &Connection, source_id: &str) -> Result<Option<i64>, IndexError> {
    Ok(connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            params![source_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?)
}

fn lookup_session_key(
    connection: &Connection,
    source_key: i64,
    session_id: &str,
) -> Result<Option<i64>, IndexError> {
    Ok(connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key, session_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?)
}

fn ordered_sources(connection: &Connection) -> Result<Vec<SourceStream>, IndexError> {
    let mut statement = connection.prepare(SOURCES_ORDERED_SQL)?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
    })?;
    let mut sources = Vec::new();
    for row in rows {
        let (source_key, bytes) = row?;
        let source_id = String::from_utf8(bytes)
            .map_err(|_| IndexError::Corrupt("source identity is not UTF-8"))?;
        v2_identity::validate_source_id(&source_id)
            .map_err(|_| IndexError::Corrupt("stored source identity is invalid"))?;
        sources.push(SourceStream {
            source_key,
            source_id,
        });
    }
    Ok(sources)
}

fn decode_session(bytes: Option<Vec<u8>>) -> Result<Option<String>, IndexError> {
    bytes
        .map(|bytes| {
            let session = String::from_utf8(bytes)
                .map_err(|_| IndexError::Corrupt("session identity is not UTF-8"))?;
            v2_identity::validate_session_id(&session)
                .map_err(|_| IndexError::Corrupt("stored session identity is invalid"))?;
            Ok(session)
        })
        .transpose()
}

type RawSourceRow = (
    String,
    i64,
    i64,
    i64,
    Option<i64>,
    i64,
    String,
    Option<Vec<u8>>,
);

type RawSessionRow = (String, i64, i64, i64, Option<i64>, i64);

fn decode_source_rows(
    source_id: &str,
    raw: Vec<RawSourceRow>,
) -> Result<Vec<CompactPageRow>, IndexError> {
    let mut rows = Vec::with_capacity(raw.len());
    for (
        event_id,
        revision,
        timestamp,
        kind_code,
        state_code,
        history_sequence,
        scope,
        session_bytes,
    ) in raw
    {
        let revision = u32::try_from(revision)
            .map_err(|_| IndexError::Corrupt("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(timestamp)
            .map_err(|_| IndexError::Corrupt("stored timestamp is invalid"))?;
        let session_id = decode_session(session_bytes)?;
        match scope.as_str() {
            "source" if session_id.is_some() => {
                return Err(IndexError::Corrupt(
                    "source-scoped row carries a session identity",
                ));
            }
            "source" | "session" => {}
            _ => return Err(IndexError::Corrupt("stored scope is invalid")),
        }
        rows.push(CompactPageRow {
            source_id: source_id.to_owned(),
            event_id,
            revision,
            observed_at_unix_ns,
            session_id,
            kind_code,
            state_code,
            history_sequence,
        });
    }
    Ok(rows)
}

fn fetch_source_rows(
    connection: &Connection,
    stream: &SourceStream,
    watermark: i64,
    before: Option<&ObservationPosition>,
    limit: usize,
) -> Result<Vec<CompactPageRow>, IndexError> {
    let limit = i64::try_from(limit).map_err(|_| IndexError::Invalid("page limit is invalid"))?;
    let raw: Vec<RawSourceRow> = if let Some(before) = before {
        let cursor_time = before.observed_at_unix_ns as i64;
        let cursor_event = before.event_id.as_str();
        let cursor_revision = i64::from(before.revision);
        let compare = stream
            .source_id
            .as_bytes()
            .cmp(before.harness_id.as_bytes());
        let (sql, bindings) = match compare {
            Ordering::Equal => (
                SOURCE_PAGE_CURSOR_SQL,
                vec![
                    rusqlite::types::Value::Integer(stream.source_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Text(cursor_event.to_owned()),
                    rusqlite::types::Value::Integer(cursor_revision),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
            Ordering::Greater => (
                SOURCE_PAGE_BEFORE_TIME_SQL,
                vec![
                    rusqlite::types::Value::Integer(stream.source_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
            Ordering::Less => (
                SOURCE_PAGE_THROUGH_TIME_SQL,
                vec![
                    rusqlite::types::Value::Integer(stream.source_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
        };
        let mut statement = connection.prepare(sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(bindings), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut statement = connection.prepare(SOURCE_PAGE_SQL)?;
        let rows = statement.query_map(params![stream.source_key, watermark, limit], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    decode_source_rows(&stream.source_id, raw)
}

fn decode_session_rows(
    source_id: &str,
    session_id: &str,
    raw: Vec<RawSessionRow>,
) -> Result<Vec<CompactPageRow>, IndexError> {
    let mut rows = Vec::with_capacity(raw.len());
    for (event_id, revision, timestamp, kind_code, state_code, history_sequence) in raw {
        let revision = u32::try_from(revision)
            .map_err(|_| IndexError::Corrupt("stored revision is invalid"))?;
        let observed_at_unix_ns = u64::try_from(timestamp)
            .map_err(|_| IndexError::Corrupt("stored timestamp is invalid"))?;
        rows.push(CompactPageRow {
            source_id: source_id.to_owned(),
            event_id,
            revision,
            observed_at_unix_ns,
            session_id: Some(session_id.to_owned()),
            kind_code,
            state_code,
            history_sequence,
        });
    }
    Ok(rows)
}

fn fetch_session_rows(
    connection: &Connection,
    stream: &SourceStream,
    session_key: i64,
    session_id: &str,
    watermark: i64,
    before: Option<&ObservationPosition>,
    limit: usize,
) -> Result<Vec<CompactPageRow>, IndexError> {
    let limit = i64::try_from(limit).map_err(|_| IndexError::Invalid("page limit is invalid"))?;
    let raw: Vec<RawSessionRow> = if let Some(before) = before {
        let cursor_time = before.observed_at_unix_ns as i64;
        let cursor_event = before.event_id.as_str();
        let cursor_revision = i64::from(before.revision);
        let compare = stream
            .source_id
            .as_bytes()
            .cmp(before.harness_id.as_bytes());
        let (sql, bindings) = match compare {
            Ordering::Equal => (
                SESSION_PAGE_CURSOR_SQL,
                vec![
                    rusqlite::types::Value::Integer(session_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Text(cursor_event.to_owned()),
                    rusqlite::types::Value::Integer(cursor_revision),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
            Ordering::Greater => (
                SESSION_PAGE_BEFORE_TIME_SQL,
                vec![
                    rusqlite::types::Value::Integer(session_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
            Ordering::Less => (
                SESSION_PAGE_THROUGH_TIME_SQL,
                vec![
                    rusqlite::types::Value::Integer(session_key),
                    rusqlite::types::Value::Integer(watermark),
                    rusqlite::types::Value::Integer(cursor_time),
                    rusqlite::types::Value::Integer(limit),
                ],
            ),
        };
        let mut statement = connection.prepare(sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(bindings), |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        let mut statement = connection.prepare(SESSION_PAGE_SQL)?;
        let rows = statement.query_map(params![session_key, watermark, limit], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    decode_session_rows(&stream.source_id, session_id, raw)
}

/// Returns one exact, newest-first keyset window for the requested scope.
///
/// `harness_id` selects one external source; `session_id` selects one
/// source-scoped session (alone it merges matching sessions across authorized
/// sources). `allowed_sources` applies broker authorization before rows are
/// emitted. `watermark` is the already-resolved snapshot receipt watermark.
///
/// Equal timestamps are ordered by external `source_id` bytes, then event ID
/// bytes, then revision. Per-source streams are fetched with `limit + 1`
/// bounds and merged in a bounded heap; no query sorts the whole store or
/// expands an equal-timestamp group beyond the page bound.
pub(crate) fn query_time_page(
    connection: &Connection,
    watermark: i64,
    harness_id: Option<&str>,
    session_id: Option<&str>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    before: Option<&ObservationPosition>,
    limit: usize,
) -> Result<CompactPage, IndexError> {
    validate_request(watermark, harness_id, session_id, before, limit)?;
    let read_limit = limit
        .checked_add(1)
        .ok_or(IndexError::Invalid("page limit overflow"))?;
    let streams = if let Some(source_id) = harness_id {
        if allowed_sources
            .is_some_and(|allowed| !allowed.iter().any(|item| item.as_str() == source_id))
        {
            Vec::new()
        } else if let Some(source_key) = lookup_source_key(connection, source_id)? {
            vec![SourceStream {
                source_key,
                source_id: source_id.to_owned(),
            }]
        } else {
            Vec::new()
        }
    } else {
        let mut streams = Vec::new();
        for stream in ordered_sources(connection)? {
            if allowed_sources.is_some_and(|allowed| {
                !allowed.iter().any(|item| item.as_str() == stream.source_id)
            }) {
                continue;
            }
            streams.push(stream);
        }
        streams
    };
    if streams.is_empty() {
        return Ok(CompactPage {
            rows: Vec::new(),
            has_more: false,
        });
    }
    let mut fetched = Vec::new();
    for stream in &streams {
        let rows = if let Some(session_id) = session_id {
            let Some(session_key) = lookup_session_key(connection, stream.source_key, session_id)?
            else {
                continue;
            };
            fetch_session_rows(
                connection,
                stream,
                session_key,
                session_id,
                watermark,
                before,
                read_limit,
            )?
        } else {
            fetch_source_rows(connection, stream, watermark, before, read_limit)?
        };
        fetched.extend(rows);
    }
    let mut heap: BinaryHeap<MergeItem> =
        fetched.into_iter().map(|row| MergeItem { row }).collect();
    let mut newest_first = Vec::with_capacity(read_limit.min(heap.len()));
    while newest_first.len() < read_limit {
        let Some(item) = heap.pop() else {
            break;
        };
        newest_first.push(item.row);
    }
    let has_more = newest_first.len() > limit;
    newest_first.truncate(limit);
    newest_first.reverse();
    Ok(CompactPage {
        rows: newest_first,
        has_more,
    })
}
