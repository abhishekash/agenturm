//! Source and session identity dictionaries for the opt-in Storage V2 layout.
//!
//! The dictionaries assign transaction-local integer keys to exact binary
//! source and source-scoped external session identities. Keys are opaque
//! internal handles: public read paths reverse-map them to the original
//! strings, and the key types deliberately do not implement ordering traits so
//! allocation order can never become event ordering.
//!
//! Identities are stored as UTF-8 BLOBs under explicit binary unique indexes,
//! so comparison is byte-exact and does not depend on SQLite collation.
//! Validation duplicates the existing store identifier rules and limits
//! (`[A-Za-z0-9][A-Za-z0-9._:/-]*`, at most 96 bytes for sources and 512 bytes
//! for sessions). Absent optional sessions remain `None`/absent rows and empty
//! strings are rejected rather than collapsed into `NULL`.

// The module is self-contained for review and integration; its crate-internal
// API is consumed by the V2 admission/reader/schema integration wiring.
#![allow(dead_code)]

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::{self, Display, Formatter};

/// Maximum byte length of a source identifier, matching the baseline store.
pub(crate) const SOURCE_ID_MAX_BYTES: usize = 96;
/// Maximum byte length of a session identifier, matching the baseline store.
pub(crate) const SESSION_ID_MAX_BYTES: usize = 512;
/// Maximum bounded page size accepted by backfill.
pub(crate) const MAX_BACKFILL_BATCH_ROWS: usize = 1024;

pub(crate) const SOURCE_KEY_TABLE: &str = "agenturm_v2_source_keys";
pub(crate) const SOURCE_KEY_INDEX: &str = "agenturm_v2_source_keys_by_value";
pub(crate) const SESSION_KEY_TABLE: &str = "agenturm_v2_session_keys";
pub(crate) const SESSION_KEY_INDEX: &str = "agenturm_v2_session_keys_by_identity";

const SOURCE_KEY_TABLE_SQL: &str = "CREATE TABLE agenturm_v2_source_keys (
    source_key INTEGER PRIMARY KEY NOT NULL CHECK(source_key > 0),
    source_id BLOB NOT NULL CHECK(typeof(source_id) = 'blob'
        AND length(source_id) BETWEEN 1 AND 96
        AND instr(source_id, X'00') = 0)
)";
const SOURCE_KEY_INDEX_SQL: &str = "CREATE UNIQUE INDEX agenturm_v2_source_keys_by_value
    ON agenturm_v2_source_keys(source_id)";
const SESSION_KEY_TABLE_SQL: &str = "CREATE TABLE agenturm_v2_session_keys (
    session_key INTEGER PRIMARY KEY NOT NULL CHECK(session_key > 0),
    source_key INTEGER NOT NULL CHECK(source_key > 0)
        REFERENCES agenturm_v2_source_keys(source_key),
    session_id BLOB NOT NULL CHECK(typeof(session_id) = 'blob'
        AND length(session_id) BETWEEN 1 AND 512
        AND instr(session_id, X'00') = 0)
)";
const SESSION_KEY_INDEX_SQL: &str = "CREATE UNIQUE INDEX agenturm_v2_session_keys_by_identity
    ON agenturm_v2_session_keys(source_key, session_id)";

/// Exact schema objects owned by this module as `(kind, name, CREATE SQL)`.
pub(crate) const SCHEMA_OBJECTS: [(&str, &str, &str); 4] = [
    ("table", SOURCE_KEY_TABLE, SOURCE_KEY_TABLE_SQL),
    ("index", SOURCE_KEY_INDEX, SOURCE_KEY_INDEX_SQL),
    ("table", SESSION_KEY_TABLE, SESSION_KEY_TABLE_SQL),
    ("index", SESSION_KEY_INDEX, SESSION_KEY_INDEX_SQL),
];

#[derive(Debug)]
pub(crate) enum IdentityError {
    InvalidSourceId,
    InvalidSessionId,
    InvalidBackfillRows,
    UnknownSourceKey,
    UnknownSessionKey,
    CorruptStoredIdentity,
    InvalidSchema,
    MeasurementUnavailable,
    Sqlite(rusqlite::Error),
}

impl Display for IdentityError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSourceId => formatter.write_str("source ID"),
            Self::InvalidSessionId => formatter.write_str("session ID"),
            Self::InvalidBackfillRows => {
                formatter.write_str("identity backfill batch rows must be in 1..=1024")
            }
            Self::UnknownSourceKey => formatter.write_str("source key is not interned"),
            Self::UnknownSessionKey => formatter.write_str("session key is not interned"),
            Self::CorruptStoredIdentity => {
                formatter.write_str("stored identity dictionary value is corrupt")
            }
            Self::InvalidSchema => formatter.write_str("identity dictionary schema is invalid"),
            Self::MeasurementUnavailable => {
                formatter.write_str("SQLite dbstat attribution is unavailable")
            }
            Self::Sqlite(error) => Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for IdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for IdentityError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Opaque internal source dictionary key. Deliberately not `Ord`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SourceKey(i64);

impl SourceKey {
    fn from_stored(value: i64) -> Result<Self, IdentityError> {
        if value > 0 {
            Ok(Self(value))
        } else {
            Err(IdentityError::CorruptStoredIdentity)
        }
    }

    pub(crate) fn sql_value(self) -> i64 {
        self.0
    }
}

/// Opaque internal source-scoped session dictionary key. Deliberately not
/// `Ord`: event chronology comes from recorded timestamps and batch receipts,
/// never from key allocation order.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SessionKey(i64);

impl SessionKey {
    fn from_stored(value: i64) -> Result<Self, IdentityError> {
        if value > 0 {
            Ok(Self(value))
        } else {
            Err(IdentityError::CorruptStoredIdentity)
        }
    }

    pub(crate) fn sql_value(self) -> i64 {
        self.0
    }
}

/// Counts produced by one bounded identity dictionary backfill call.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct BackfillReport {
    pub(crate) observations: u64,
    pub(crate) sources_inserted: u64,
    pub(crate) sessions_inserted: u64,
    pub(crate) batches: u64,
}

/// Measured dictionary storage metadata. Logical byte fields are exact sums of
/// stored identity bytes; measured fields come from SQLite `dbstat` pages for
/// the dictionary tables and indexes (overflow pages included, no guessing).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub(crate) struct IdentityStorageMetadata {
    pub(crate) source_rows: u64,
    pub(crate) session_rows: u64,
    pub(crate) source_identity_bytes: u64,
    pub(crate) session_identity_bytes: u64,
    pub(crate) source_table_bytes: u64,
    pub(crate) source_index_bytes: u64,
    pub(crate) session_table_bytes: u64,
    pub(crate) session_index_bytes: u64,
    pub(crate) measured_total_bytes: u64,
}

pub(crate) fn create_schema(connection: &Connection) -> Result<(), IdentityError> {
    for (_, _, sql) in SCHEMA_OBJECTS {
        connection.execute_batch(sql)?;
    }
    Ok(())
}

pub(crate) fn validate_schema(connection: &Connection) -> Result<(), IdentityError> {
    for (kind, name, expected) in SCHEMA_OBJECTS {
        let sql: Option<String> = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE type = ?1 AND name = ?2",
                params![kind, name],
                |row| row.get(0),
            )
            .optional()?;
        if sql.as_deref() != Some(expected) {
            return Err(IdentityError::InvalidSchema);
        }
    }
    Ok(())
}

fn validate_legacy_identifier(
    value: &str,
    max_bytes: usize,
    invalid: IdentityError,
) -> Result<(), IdentityError> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
    {
        return Err(invalid);
    }
    Ok(())
}

pub(crate) fn validate_source_id(value: &str) -> Result<(), IdentityError> {
    validate_legacy_identifier(value, SOURCE_ID_MAX_BYTES, IdentityError::InvalidSourceId)
}

pub(crate) fn validate_session_id(value: &str) -> Result<(), IdentityError> {
    validate_legacy_identifier(value, SESSION_ID_MAX_BYTES, IdentityError::InvalidSessionId)
}

fn ensure_source_exists(
    connection: &Connection,
    source_key: SourceKey,
) -> Result<(), IdentityError> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_v2_source_keys WHERE source_key = ?1
         )",
        [source_key.sql_value()],
        |row| row.get(0),
    )?;
    if exists {
        Ok(())
    } else {
        Err(IdentityError::UnknownSourceKey)
    }
}

fn insert_source(
    connection: &Connection,
    source_id: &str,
) -> Result<(SourceKey, bool), IdentityError> {
    validate_source_id(source_id)?;
    let inserted = connection.execute(
        "INSERT INTO agenturm_v2_source_keys(source_id) VALUES (?1)
         ON CONFLICT(source_id) DO NOTHING",
        params![source_id.as_bytes()],
    )?;
    if inserted > 1 {
        return Err(IdentityError::CorruptStoredIdentity);
    }
    let key: Option<i64> = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            params![source_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let key = SourceKey::from_stored(key.ok_or(IdentityError::CorruptStoredIdentity)?)?;
    Ok((key, inserted == 1))
}

pub(crate) fn intern_source(
    transaction: &Transaction<'_>,
    source_id: &str,
) -> Result<SourceKey, IdentityError> {
    Ok(insert_source(transaction, source_id)?.0)
}

fn insert_session(
    connection: &Connection,
    source_key: SourceKey,
    session_id: &str,
) -> Result<(SessionKey, bool), IdentityError> {
    validate_session_id(session_id)?;
    ensure_source_exists(connection, source_key)?;
    let inserted = connection.execute(
        "INSERT INTO agenturm_v2_session_keys(source_key, session_id) VALUES (?1, ?2)
         ON CONFLICT(source_key, session_id) DO NOTHING",
        params![source_key.sql_value(), session_id.as_bytes()],
    )?;
    if inserted > 1 {
        return Err(IdentityError::CorruptStoredIdentity);
    }
    let key: Option<i64> = connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key.sql_value(), session_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    let key = SessionKey::from_stored(key.ok_or(IdentityError::CorruptStoredIdentity)?)?;
    Ok((key, inserted == 1))
}

pub(crate) fn intern_session(
    transaction: &Transaction<'_>,
    source_key: SourceKey,
    session_id: &str,
) -> Result<SessionKey, IdentityError> {
    Ok(insert_session(transaction, source_key, session_id)?.0)
}

pub(crate) fn intern_optional_session(
    transaction: &Transaction<'_>,
    source_key: SourceKey,
    session_id: Option<&str>,
) -> Result<Option<SessionKey>, IdentityError> {
    match session_id {
        None => Ok(None),
        Some(session_id) => Ok(Some(intern_session(transaction, source_key, session_id)?)),
    }
}

pub(crate) fn intern_source_session(
    transaction: &Transaction<'_>,
    source_id: &str,
    session_id: Option<&str>,
) -> Result<(SourceKey, Option<SessionKey>), IdentityError> {
    let source_key = intern_source(transaction, source_id)?;
    let session_key = intern_optional_session(transaction, source_key, session_id)?;
    Ok((source_key, session_key))
}

pub(crate) fn lookup_source(
    connection: &Connection,
    source_id: &str,
) -> Result<Option<SourceKey>, IdentityError> {
    validate_source_id(source_id)?;
    let key: Option<i64> = connection
        .query_row(
            "SELECT source_key FROM agenturm_v2_source_keys WHERE source_id = ?1",
            params![source_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    key.map(SourceKey::from_stored).transpose()
}

pub(crate) fn lookup_session(
    connection: &Connection,
    source_key: SourceKey,
    session_id: &str,
) -> Result<Option<SessionKey>, IdentityError> {
    validate_session_id(session_id)?;
    let key: Option<i64> = connection
        .query_row(
            "SELECT session_key FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key.sql_value(), session_id.as_bytes()],
            |row| row.get(0),
        )
        .optional()?;
    key.map(SessionKey::from_stored).transpose()
}

pub(crate) fn lookup_optional_session(
    connection: &Connection,
    source_key: SourceKey,
    session_id: Option<&str>,
) -> Result<Option<SessionKey>, IdentityError> {
    match session_id {
        None => Ok(None),
        Some(session_id) => lookup_session(connection, source_key, session_id),
    }
}

fn decode_identity(bytes: Vec<u8>, max_bytes: usize) -> Result<String, IdentityError> {
    let value = String::from_utf8(bytes).map_err(|_| IdentityError::CorruptStoredIdentity)?;
    validate_legacy_identifier(&value, max_bytes, IdentityError::CorruptStoredIdentity)?;
    Ok(value)
}

pub(crate) fn source_id(
    connection: &Connection,
    source_key: SourceKey,
) -> Result<String, IdentityError> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT source_id FROM agenturm_v2_source_keys WHERE source_key = ?1",
            [source_key.sql_value()],
            |row| row.get(0),
        )
        .optional()?;
    let bytes = bytes.ok_or(IdentityError::UnknownSourceKey)?;
    decode_identity(bytes, SOURCE_ID_MAX_BYTES)
}

pub(crate) fn session_id(
    connection: &Connection,
    source_key: SourceKey,
    session_key: SessionKey,
) -> Result<String, IdentityError> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT session_id FROM agenturm_v2_session_keys
             WHERE session_key = ?1 AND source_key = ?2",
            params![session_key.sql_value(), source_key.sql_value()],
            |row| row.get(0),
        )
        .optional()?;
    let bytes = bytes.ok_or(IdentityError::UnknownSessionKey)?;
    decode_identity(bytes, SESSION_ID_MAX_BYTES)
}

pub(crate) fn optional_session_id(
    connection: &Connection,
    source_key: SourceKey,
    session_key: Option<SessionKey>,
) -> Result<Option<String>, IdentityError> {
    session_key
        .map(|session_key| session_id(connection, source_key, session_key))
        .transpose()
}

type BackfillCursor = (String, String, i64);
type BackfillRow = (String, String, i64, Option<String>);

fn backfill_page(
    connection: &Connection,
    cursor: Option<&BackfillCursor>,
    limit: i64,
    capacity: usize,
) -> Result<Vec<BackfillRow>, IdentityError> {
    let mut rows = Vec::with_capacity(capacity);
    if let Some((source_id, event_id, revision)) = cursor {
        let mut statement = connection.prepare(
            "SELECT source_id, event_id, revision, session_id
             FROM agenturm_observations
             WHERE (source_id, event_id, revision) > (?1, ?2, ?3)
             ORDER BY source_id, event_id, revision
             LIMIT ?4",
        )?;
        let selected =
            statement.query_map(params![source_id, event_id, revision, limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
        for row in selected {
            rows.push(row?);
        }
    } else {
        let mut statement = connection.prepare(
            "SELECT source_id, event_id, revision, session_id
             FROM agenturm_observations
             ORDER BY source_id, event_id, revision
             LIMIT ?1",
        )?;
        let selected = statement.query_map(params![limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in selected {
            rows.push(row?);
        }
    }
    Ok(rows)
}

/// Idempotently interns all source and optional session identities already
/// present in the candidate's legacy-shaped observation rows using bounded
/// keyset pages. The caller owns the transaction, so a failed batch rolls back
/// every dictionary key it inserted.
pub(crate) fn backfill_from_observations(
    transaction: &Transaction<'_>,
    batch_rows: usize,
) -> Result<BackfillReport, IdentityError> {
    if !(1..=MAX_BACKFILL_BATCH_ROWS).contains(&batch_rows) {
        return Err(IdentityError::InvalidBackfillRows);
    }
    let limit = i64::try_from(batch_rows).map_err(|_| IdentityError::InvalidBackfillRows)?;
    let mut report = BackfillReport::default();
    let mut cursor: Option<BackfillCursor> = None;
    loop {
        let rows = backfill_page(transaction, cursor.as_ref(), limit, batch_rows)?;
        if rows.is_empty() {
            break;
        }
        report.batches += 1;
        let row_count = rows.len();
        for (source_id, event_id, revision, session_id) in rows {
            let (source_key, source_inserted) = insert_source(transaction, &source_id)?;
            if source_inserted {
                report.sources_inserted += 1;
            }
            if let Some(session_id) = session_id {
                let (_, session_inserted) = insert_session(transaction, source_key, &session_id)?;
                if session_inserted {
                    report.sessions_inserted += 1;
                }
            }
            report.observations += 1;
            cursor = Some((source_id, event_id, revision));
        }
        if row_count < batch_rows {
            break;
        }
    }
    Ok(report)
}

fn map_dbstat_error(error: rusqlite::Error) -> IdentityError {
    let unavailable = match &error {
        rusqlite::Error::SqliteFailure(_, Some(message)) => {
            message.contains("no such table: dbstat")
                || message.contains("no such module: dbstat")
                || message.contains("no such vtab")
        }
        _ => false,
    };
    if unavailable {
        IdentityError::MeasurementUnavailable
    } else {
        IdentityError::Sqlite(error)
    }
}

fn measure_object_bytes(connection: &Connection) -> Result<BTreeMap<String, u64>, IdentityError> {
    let mut statement = connection
        .prepare(
            "SELECT name, COALESCE(SUM(pgsize), 0)
             FROM dbstat
             WHERE name IN (?1, ?2, ?3, ?4)
             GROUP BY name",
        )
        .map_err(map_dbstat_error)?;
    let mut rows = statement
        .query(params![
            SOURCE_KEY_TABLE,
            SOURCE_KEY_INDEX,
            SESSION_KEY_TABLE,
            SESSION_KEY_INDEX
        ])
        .map_err(map_dbstat_error)?;
    let mut bytes = BTreeMap::new();
    while let Some(row) = rows.next().map_err(map_dbstat_error)? {
        let name: String = row.get(0).map_err(map_dbstat_error)?;
        let value: i64 = row.get(1).map_err(map_dbstat_error)?;
        let value = u64::try_from(value).map_err(|_| IdentityError::CorruptStoredIdentity)?;
        bytes.insert(name, value);
    }
    Ok(bytes)
}

fn nonnegative(value: i64) -> Result<u64, IdentityError> {
    u64::try_from(value).map_err(|_| IdentityError::CorruptStoredIdentity)
}

/// Measures rows, logical identity bytes, and exact SQLite page bytes for the
/// dictionary tables and their unique indexes. Callers merge these fields into
/// measured storage metadata so dictionary overhead is never omitted.
pub(crate) fn measure_storage(
    connection: &Connection,
) -> Result<IdentityStorageMetadata, IdentityError> {
    validate_schema(connection)?;
    let (source_rows, source_identity_bytes): (i64, i64) = connection.query_row(
        "SELECT COUNT(*), COALESCE(SUM(length(source_id)), 0)
         FROM agenturm_v2_source_keys",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (session_rows, session_identity_bytes): (i64, i64) = connection.query_row(
        "SELECT COUNT(*), COALESCE(SUM(length(session_id)), 0)
         FROM agenturm_v2_session_keys",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let object_bytes = measure_object_bytes(connection)?;
    let source_table_bytes = *object_bytes.get(SOURCE_KEY_TABLE).unwrap_or(&0);
    let source_index_bytes = *object_bytes.get(SOURCE_KEY_INDEX).unwrap_or(&0);
    let session_table_bytes = *object_bytes.get(SESSION_KEY_TABLE).unwrap_or(&0);
    let session_index_bytes = *object_bytes.get(SESSION_KEY_INDEX).unwrap_or(&0);
    let measured_total_bytes = source_table_bytes
        .checked_add(source_index_bytes)
        .and_then(|value| value.checked_add(session_table_bytes))
        .and_then(|value| value.checked_add(session_index_bytes))
        .ok_or(IdentityError::CorruptStoredIdentity)?;
    Ok(IdentityStorageMetadata {
        source_rows: nonnegative(source_rows)?,
        session_rows: nonnegative(session_rows)?,
        source_identity_bytes: nonnegative(source_identity_bytes)?,
        session_identity_bytes: nonnegative(session_identity_bytes)?,
        source_table_bytes,
        source_index_bytes,
        session_table_bytes,
        session_index_bytes,
        measured_total_bytes,
    })
}
