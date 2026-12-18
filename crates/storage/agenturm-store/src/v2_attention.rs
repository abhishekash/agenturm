//! Compact attention readers and request projection helpers for Storage V2.
//!
//! # Candidate-only status and integration obligations
//!
//! This module is a crate-private candidate implementation. It is not wired
//! into `Store::open`, schema-36 candidate validation or production attention
//! dispatch in this change, and it never enables V2 automatically. The
//! orchestrator must register the module as `pub(crate) mod v2_attention;` and
//! dispatch the V1 pending request, native attention and containment methods
//! (`query_pending_requests`, `query_native_attention` and
//! `contains_native_attention_event`) to the crate-private functions below
//! after explicit candidate activation.
//!
//! Pending request reads resolve the compact snapshot inside one read fence,
//! apply cursor/snapshot/scope-digest validation, enforce source restrictions
//! before the page limit, read the snapshot interval projection in
//! `agenturm_request_index`, merge only exact bridge rows when the optional
//! native attention tables are installed, and construct the unchanged V1
//! `RequestPage` contract. The index is maintained by C05 admission using the
//! shared `request_projection::pending_requests` reducer. The projection
//! helpers below expose the same reducer-backed affected-key rebuild over
//! compact rows for retention/backfill wiring without touching unrelated keys.
//! Rebuilds require an existing writer transaction and use a savepoint so a
//! later affected-key failure cannot leave earlier projections changed.
//!
//! Native attention reads use the existing source-bound bridge tables when
//! they are present alongside compact storage, translate the support-observation
//! predicate to compact source/session keys, and apply dual collector/target
//! authorization before returning a page. When the optional tables are absent
//! the page is empty and containment is false, matching an unported bridge.
//! Request pending cursor digests require an initialized compact
//! `agenturm_store_meta.history_identity`; a missing identity fails closed.

#![allow(dead_code)]

use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::{
    ExtensionId, Observation as KernelObservation,
    ObservationIdentity as KernelObservationIdentity, ObservationScope as KernelObservationScope,
    ReadSnapshot,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use super::native_attention::{
    NativeAttentionKind, NativeAttentionPage, NativeAttentionPending, NativeAttentionQuery,
    NativeAttentionScope, is_attention_event_id,
};
use super::request_index_page::{RequestCursor, RequestPage, RequestPageRow, RequestQuery};
use super::request_projection::{self, ProjectedRequest};
use super::v2_admission::{self, AdmissionError};
use super::v2_identity::{self, IdentityError};
use super::v2_kind;
use super::workspace_ledger::WorkspaceAnchor;
use super::{Result, StoreError};

const MAX_LIMIT: usize = 1_000;
const MAX_PENDING: usize = 1_000;
const REQUEST_PROJECTION_PAGE_ROWS: usize = 4_096;
const MAX_KIND_JSON_BYTES: usize = 128 * 1024;

/// Compact native attention pending predicate. The V1 support predicate is
/// translated from wide text columns to C02 dictionary lookups and the compact
/// observation session index. Parameters: ?1 compact snapshot watermark.
const COMPACT_PENDING: &str = "o.kind IN ('approval_requested','reply_requested')
    AND o.source_id IS NOT NULL
    AND o.history_sequence<=?1
    AND NOT EXISTS (
        SELECT 1 FROM agenturm_native_attention_events resolution
        WHERE resolution.collector_id=o.collector_id AND resolution.sender_id=o.sender_id
          AND resolution.request_digest=o.request_digest AND resolution.kind='request_resolved'
          AND resolution.history_sequence<=?1
    )
    AND EXISTS (
        SELECT 1 FROM agenturm_observations support
        WHERE support.source_key = (
                SELECT source_key FROM agenturm_v2_source_keys
                WHERE source_id = CAST(o.source_id AS BLOB))
          AND support.session_key = (
                SELECT session_key FROM agenturm_v2_session_keys session_key_row
                JOIN agenturm_v2_source_keys source_row
                  ON source_row.source_key = session_key_row.source_key
                WHERE source_row.source_id = CAST(o.source_id AS BLOB)
                  AND session_key_row.session_id = CAST(o.session_id AS BLOB))
          AND support.scope='session' AND support.turn_id=o.turn_id
          AND support.worker_id IS o.worker_id AND support.history_sequence<=?1
    )";

pub(crate) const REQUEST_INDEX_ROWS_SQL: &str =
    "SELECT source_id,session_id,turn_id,worker_id,event_id,revision,observed_at_unix_ns,kind,reason
     FROM agenturm_request_index
     WHERE valid_from<=?1 AND (valid_until IS NULL OR valid_until>?1)
       AND (?2 IS NULL OR source_id=?2)
       AND (?3 IS NULL OR session_id=?3)
       AND (?4 IS NULL OR source_id IN (SELECT value FROM json_each(?4)))
       AND (?5 IS NULL OR ((observed_at_unix_ns=0),observed_at_unix_ns,source_id,session_id,event_id,revision)
                         >= (?11,?5,?6,?7,?8,?9))
     ORDER BY (observed_at_unix_ns=0),observed_at_unix_ns,source_id,session_id,event_id,revision
     LIMIT ?10";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestCursorWire {
    snapshot_id: ReadSnapshot,
    scope_digest: [u8; 32],
    last: RequestPageRow,
}

fn request_cursor_view(cursor: &RequestCursor) -> Result<RequestCursorWire> {
    serde_json::from_value(serde_json::to_value(cursor)?).map_err(StoreError::from)
}

fn request_cursor(
    snapshot_id: ReadSnapshot,
    scope_digest: [u8; 32],
    last: RequestPageRow,
) -> Result<RequestCursor> {
    let wire = RequestCursorWire {
        snapshot_id,
        scope_digest,
        last,
    };
    serde_json::from_value(serde_json::to_value(wire)?).map_err(StoreError::from)
}

type RequestOrder<'a> = (
    bool,
    u64,
    &'a str,
    &'a str,
    &'a str,
    u32,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    &'a str,
);

fn request_order_key(row: &RequestPageRow) -> RequestOrder<'_> {
    (
        row.timestamp == 0,
        row.timestamp,
        row.owner.harness_id.as_str(),
        &row.owner.session_id,
        &row.event_id,
        row.revision,
        row.owner.turn_id.as_deref(),
        row.owner.worker_id.as_deref(),
        row.kind.as_str(),
        &row.reason,
    )
}

fn parse_source(source: &str) -> Result<ExtensionId> {
    ExtensionId::parse(source).map_err(|_| StoreError::Invalid("invalid retained request source"))
}

pub(crate) fn query_pending_requests(
    connection: &Connection,
    query: &RequestQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<Option<RequestPage>> {
    if !(1..=MAX_LIMIT).contains(&query.limit)
        || query.session_id.as_ref().is_some_and(|id| {
            query.source_id.is_none()
                || id.is_empty()
                || id.len() > 512
                || id.chars().any(char::is_control)
        })
        || query
            .source_id
            .as_ref()
            .is_some_and(|source| allowed_sources.is_some_and(|sources| !sources.contains(source)))
    {
        return Err(StoreError::Invalid(
            "invalid request read scope or page limit",
        ));
    }
    with_read_fence(connection, |connection| {
        let cursor = query.after.as_ref().map(request_cursor_view).transpose()?;
        if cursor
            .as_ref()
            .is_some_and(|after| query.snapshot_id.is_some_and(|id| id != after.snapshot_id))
        {
            return Err(StoreError::Invalid("request cursor snapshot mismatch"));
        }
        let requested = query
            .snapshot_id
            .or_else(|| cursor.as_ref().map(|after| after.snapshot_id));
        let (snapshot_id, watermark) =
            v2_admission::resolve_compact_snapshot(connection, requested)
                .map_err(map_admission_error)?;
        let (ready, ready_from): (bool, i64) = connection.query_row(
            "SELECT ready, ready_from FROM agenturm_request_index_state WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if !ready || watermark < ready_from {
            return Ok(None);
        }
        let identity = super::read_history_identity(connection)?;
        let scope_digest: [u8; 32] = Sha256::digest(serde_json::to_vec(&(
            "agenturm.pending-requests/1",
            identity,
            &query.source_id,
            &query.session_id,
            allowed_sources,
        ))?)
        .into();
        if cursor
            .as_ref()
            .is_some_and(|after| after.scope_digest != scope_digest)
        {
            return Err(StoreError::Invalid("request cursor scope mismatch"));
        }
        let mut pending = index_rows(
            connection,
            watermark,
            query,
            cursor.as_ref(),
            allowed_sources,
        )?;
        let (bridge, partial) = pending_native_rows(
            connection,
            watermark,
            query.source_id.as_ref().map(ExtensionId::as_str),
            query.session_id.as_deref(),
            allowed_sources,
            true,
            MAX_PENDING,
        )?;
        for row in bridge {
            let (kind, reason) = match row.kind {
                NativeAttentionKind::ApprovalRequested => {
                    (NativeRequestKind::Approval, "native_approval_request")
                }
                NativeAttentionKind::ReplyRequested => {
                    (NativeRequestKind::UserInput, "native_user_input_request")
                }
                _ => {
                    return Err(StoreError::Invalid(
                        "unexpected pending bridge request kind",
                    ));
                }
            };
            pending.push(RequestPageRow {
                owner: WorkspaceAnchor {
                    harness_id: parse_source(&row.scope.source_id)?,
                    session_id: row.scope.session_id,
                    turn_id: Some(row.scope.turn_id),
                    worker_id: row.scope.worker_id,
                },
                event_id: row.event_id,
                revision: 0,
                timestamp: row.receipt_time_unix_ns,
                kind,
                reason: reason.into(),
            });
        }
        if let Some(after) = cursor.as_ref() {
            pending.retain(|row| request_order_key(row) > request_order_key(&after.last));
        }
        pending
            .sort_unstable_by(|left, right| request_order_key(left).cmp(&request_order_key(right)));
        pending.dedup();
        let has_more = pending.len() > query.limit;
        pending.truncate(query.limit);
        let next = has_more
            .then(|| {
                let last = pending
                    .last()
                    .ok_or(StoreError::Invalid("request page cursor is unavailable"))?
                    .clone();
                request_cursor(snapshot_id, scope_digest, last)
            })
            .transpose()?;
        Ok(Some(RequestPage {
            pending,
            snapshot_id,
            next,
            partial,
        }))
    })
}

fn index_rows(
    connection: &Connection,
    watermark: i64,
    query: &RequestQuery,
    cursor: Option<&RequestCursorWire>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<Vec<RequestPageRow>> {
    let last = cursor.map(|cursor| &cursor.last);
    let timestamp = last
        .map(|row| i64::try_from(row.timestamp))
        .transpose()
        .map_err(|_| StoreError::Invalid("invalid request cursor timestamp"))?;
    let mut statement = connection.prepare_cached(REQUEST_INDEX_ROWS_SQL)?;
    let allowed_json = allowed_sources_json(allowed_sources)?;
    let rows = statement.query_map(
        params![
            watermark,
            query.source_id.as_ref().map(ExtensionId::as_str),
            query.session_id,
            allowed_json,
            timestamp,
            last.map(|row| row.owner.harness_id.as_str()),
            last.map(|row| row.owner.session_id.as_str()),
            last.map(|row| row.event_id.as_str()),
            last.map(|row| row.revision),
            i64::try_from(query.limit + 2)
                .map_err(|_| StoreError::Invalid("request page limit is invalid"))?,
            last.map(|row| row.timestamp == 0)
        ],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, u32>(5)?,
                row.get::<_, u64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
            ))
        },
    )?;
    let mut pending = Vec::new();
    for row in rows {
        let (source, session_id, turn_id, worker_id, event_id, revision, timestamp, kind, reason) =
            row?;
        let kind = match kind.as_str() {
            "approval" => NativeRequestKind::Approval,
            "user_input" => NativeRequestKind::UserInput,
            _ => {
                return Err(StoreError::Invalid("unexpected indexed request kind"));
            }
        };
        pending.push(RequestPageRow {
            owner: WorkspaceAnchor {
                harness_id: parse_source(&source)?,
                session_id,
                turn_id,
                worker_id,
            },
            event_id,
            revision,
            timestamp,
            kind,
            reason,
        });
    }
    Ok(pending)
}

fn allowed_sources_json(allowed_sources: Option<&BTreeSet<ExtensionId>>) -> Result<Option<String>> {
    Ok(allowed_sources.map(serde_json::to_string).transpose()?)
}

pub(crate) fn query_native_attention(
    connection: &Connection,
    query: &NativeAttentionQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<NativeAttentionPage> {
    if !(1..=MAX_PENDING).contains(&query.limit)
        || query.session_id.as_ref().is_some_and(|id| {
            query.source_id.is_none()
                || id.is_empty()
                || id.len() > 512
                || id.chars().any(char::is_control)
        })
        || query
            .source_id
            .as_ref()
            .is_some_and(|source| allowed_sources.is_some_and(|sources| !sources.contains(source)))
    {
        return Err(StoreError::Invalid(
            "invalid native attention read scope or page limit",
        ));
    }
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) =
            v2_admission::resolve_compact_snapshot(connection, query.snapshot_id)
                .map_err(map_admission_error)?;
        let (pending, truncated) = pending_native_rows(
            connection,
            watermark,
            query.source_id.as_ref().map(ExtensionId::as_str),
            query.session_id.as_deref(),
            allowed_sources,
            false,
            query.limit,
        )?;
        Ok(NativeAttentionPage {
            snapshot_id,
            pending,
            truncated,
            receiver_time_unix_ns: if query.include_receiver_clock && query.snapshot_id.is_none() {
                receiver_time_unix_ns().map(|time| time as u64)
            } else {
                None
            },
        })
    })
}

pub(crate) fn contains_native_attention_event(
    connection: &Connection,
    anchor: &WorkspaceAnchor,
    event_id: &str,
    revision: u32,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<bool> {
    if revision != 0
        || !is_attention_event_id(event_id)
        || anchor.turn_id.is_none()
        || !native_attention_table_exists(connection)?
    {
        return Ok(false);
    }
    with_read_fence(connection, |connection| {
        let (_, watermark) = v2_admission::resolve_compact_snapshot(connection, None)
            .map_err(map_admission_error)?;
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM agenturm_native_attention_events o
             WHERE {COMPACT_PENDING} AND o.event_id=?2 AND o.source_id=?3 AND o.session_id=?4
                 AND o.turn_id=?5 AND o.worker_id IS ?6
                 AND (?7 IS NULL OR (o.collector_id IN (SELECT value FROM json_each(?7))
                                     AND o.source_id IN (SELECT value FROM json_each(?7)))))"
        );
        let allowed_json = allowed_sources_json(allowed_sources)?;
        Ok(connection.query_row(
            &sql,
            params![
                watermark,
                event_id,
                anchor.harness_id.as_str(),
                anchor.session_id,
                anchor.turn_id,
                anchor.worker_id,
                allowed_json
            ],
            |row| row.get(0),
        )?)
    })
}

fn native_attention_table_exists(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                       WHERE type = 'table' AND name = 'agenturm_native_attention_events')",
        [],
        |row| row.get(0),
    )?)
}

fn pending_native_rows(
    connection: &Connection,
    watermark: i64,
    source_id: Option<&str>,
    session_id: Option<&str>,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    oldest_first: bool,
    limit: usize,
) -> Result<(Vec<NativeAttentionPending>, bool)> {
    if !native_attention_table_exists(connection)? {
        return Ok((Vec::new(), false));
    }
    let order = if oldest_first {
        "o.receipt_time_unix_ns, o.source_id, o.session_id, o.event_id"
    } else {
        "o.history_sequence DESC"
    };
    let sql = format!(
        "SELECT event_id,o.kind,receipt_time_unix_ns,source_id,session_id,turn_id,
                worker_id,source_time_unix_ns
         FROM agenturm_native_attention_events o WHERE {COMPACT_PENDING}
           AND (?2 IS NULL OR o.source_id=?2)
           AND (?3 IS NULL OR o.session_id=?3)
           AND (?4 IS NULL OR (o.collector_id IN (SELECT value FROM json_each(?4))
                               AND o.source_id IN (SELECT value FROM json_each(?4))))
         ORDER BY {order} LIMIT ?5"
    );
    let allowed_json = allowed_sources_json(allowed_sources)?;
    let mut statement = connection.prepare(&sql)?;
    let mut rows = statement.query(params![
        watermark,
        source_id,
        session_id,
        allowed_json,
        i64::try_from(limit + 1)
            .map_err(|_| StoreError::Invalid("attention page limit is invalid"))?
    ])?;
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        let kind = match row.get::<_, String>(1)?.as_str() {
            "approval_requested" => NativeAttentionKind::ApprovalRequested,
            "reply_requested" => NativeAttentionKind::ReplyRequested,
            _ => {
                return Err(StoreError::Invalid(
                    "unexpected retained native attention kind",
                ));
            }
        };
        let receipt_time_unix_ns: u64 = row.get(2)?;
        let source_id: String = row.get(3)?;
        let session_id: String = row.get(4)?;
        let turn_id: String = row.get(5)?;
        let worker_id: Option<String> = row.get(6)?;
        let source_time_unix_ns: Option<u64> = row.get(7)?;
        pending.push(NativeAttentionPending {
            event_id: row.get(0)?,
            kind,
            receipt_time_unix_ns,
            source_time_unix_ns,
            scope: NativeAttentionScope {
                source_id,
                session_id,
                turn_id,
                worker_id,
            },
        });
    }
    let truncated = pending.len() > limit;
    pending.truncate(limit);
    Ok((pending, truncated))
}

fn receiver_time_unix_ns() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .filter(|at| *at > 0)
}

pub(crate) fn affected_request_sessions(
    connection: &Connection,
    source_id: &str,
    events: &[&str],
) -> Result<Vec<(String, String)>> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let Some(source_key) =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity_error)?
    else {
        return Ok(Vec::new());
    };
    let events_json = serde_json::to_string(events)?;
    let mut statement = connection.prepare_cached(
        "SELECT DISTINCT session_key_row.session_key, session_key_row.session_id
         FROM json_each(?2) AS event
         CROSS JOIN agenturm_observations AS observation
         JOIN agenturm_v2_session_keys AS session_key_row
           ON session_key_row.session_key = observation.session_key
          AND session_key_row.source_key = observation.source_key
         WHERE observation.source_key = ?1 AND observation.event_id = event.value
           AND observation.scope = 'session' AND observation.session_key IS NOT NULL
           AND observation.kind_code IN (?3, ?4, ?5)
         ORDER BY session_key_row.session_id",
    )?;
    let rows = statement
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
    let mut sessions = Vec::with_capacity(rows.len());
    for (key, bytes) in rows {
        let session = decode_session_bytes(&bytes)?;
        let Some(stored_key) = v2_identity::lookup_session(connection, source_key, &session)
            .map_err(map_identity_error)?
        else {
            return Err(StoreError::Invalid("stored session identity is invalid"));
        };
        if stored_key.sql_value() != key {
            return Err(StoreError::Invalid("stored session identity is invalid"));
        }
        sessions.push((source_id.to_owned(), session));
    }
    sessions.sort();
    sessions.dedup();
    Ok(sessions)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct IndexedRequest {
    revision: u32,
    timestamp: i64,
    turn_id: Option<String>,
    worker_id: Option<String>,
    kind: String,
    reason: String,
    request_id: Option<String>,
}

impl IndexedRequest {
    fn from_projected(row: ProjectedRequest) -> Result<(String, Self)> {
        Ok((
            row.event_id,
            Self {
                revision: row.revision,
                timestamp: i64::try_from(row.timestamp)
                    .map_err(|_| StoreError::Invalid("request timestamp exceeds SQLite INTEGER"))?,
                turn_id: row.owner.turn_id,
                worker_id: row.owner.worker_id,
                kind: row.kind.as_str().into(),
                reason: row.reason.into(),
                request_id: row.request_id,
            },
        ))
    }
}

pub(crate) fn rebuild_request_projection(
    connection: &Connection,
    keys: &[(String, String)],
    sequence: i64,
) -> Result<()> {
    if connection.is_autocommit() {
        return Err(StoreError::Invalid(
            "request projection rebuild requires writer transaction",
        ));
    }
    if sequence < 0 {
        return Err(StoreError::Invalid(
            "request projection watermark is invalid",
        ));
    }

    connection.execute_batch("SAVEPOINT c08_request_projection_rebuild")?;
    let result = rebuild_request_projection_in_savepoint(connection, keys, sequence);
    match result {
        Ok(()) => {
            connection.execute_batch("RELEASE c08_request_projection_rebuild")?;
            Ok(())
        }
        Err(error) => {
            connection.execute_batch(
                "ROLLBACK TO c08_request_projection_rebuild;
                 RELEASE c08_request_projection_rebuild",
            )?;
            Err(error)
        }
    }
}

fn rebuild_request_projection_in_savepoint(
    connection: &Connection,
    keys: &[(String, String)],
    sequence: i64,
) -> Result<()> {
    for (source_id, session_id) in keys.iter().collect::<BTreeSet<_>>() {
        rebuild_request_session(connection, source_id, session_id, sequence)?;
    }
    Ok(())
}

fn rebuild_request_session(
    connection: &Connection,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<()> {
    let has_future_interval: bool = connection.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM agenturm_request_index
             WHERE source_id = ?1 AND session_id = ?2
               AND (valid_from > ?3 OR (valid_until IS NOT NULL AND valid_until > ?3))
         )",
        params![source_id, session_id, sequence],
        |row| row.get(0),
    )?;
    if has_future_interval {
        return Err(StoreError::Invalid(
            "request projection watermark precedes retained intervals",
        ));
    }

    let source_key =
        v2_identity::lookup_source(connection, source_id).map_err(map_identity_error)?;
    let session_key = match source_key {
        Some(source_key) => v2_identity::lookup_session(connection, source_key, session_id)
            .map_err(map_identity_error)?,
        None => None,
    };
    let observations = match (source_key, session_key) {
        (Some(source_key), Some(session_key)) => read_transition_observations(
            connection,
            source_key.sql_value(),
            session_key.sql_value(),
            source_id,
            session_id,
            sequence,
        )?,
        _ => Vec::new(),
    };
    let mut next = request_projection::pending_requests(&observations)
        .into_iter()
        .map(IndexedRequest::from_projected)
        .collect::<Result<BTreeMap<_, _>>>()?;
    let current = connection
        .prepare_cached(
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
                .prepare_cached(
                    "DELETE FROM agenturm_request_index
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start])?;
        } else {
            connection
                .prepare_cached(
                    "UPDATE agenturm_request_index SET valid_until = ?5
                     WHERE source_id = ?1 AND session_id = ?2 AND event_id = ?3
                       AND valid_from = ?4",
                )?
                .execute(params![source_id, session_id, event, start, sequence])?;
        }
    }
    let mut insert = connection.prepare_cached(
        "INSERT INTO agenturm_request_index
            (source_id, session_id, event_id, revision, observed_at_unix_ns,
             turn_id, worker_id, kind, reason, request_id, valid_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    for (event, row) in next {
        insert.execute(params![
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

fn read_transition_observations(
    connection: &Connection,
    source_key: i64,
    session_key: i64,
    source_id: &str,
    session_id: &str,
    sequence: i64,
) -> Result<Vec<KernelObservation>> {
    let harness_id = ExtensionId::parse(source_id)
        .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    let mut observations = Vec::new();
    let mut before: Option<(i64, String, i64)> = None;
    loop {
        let mut raw_rows = Vec::new();
        if let Some((before_time, before_event, before_revision)) = before.take() {
            let mut statement = connection.prepare_cached(
                "SELECT o.event_id, o.revision, o.worker_id, o.turn_id, o.operation_id,
                        o.observed_at_unix_ns, length(CAST(o.kind_json AS BLOB)),
                        o.kind_json, o.kind_code, o.state_code
                 FROM agenturm_observations AS o
                 INDEXED BY agenturm_observations_by_session
                 WHERE o.source_key = ?1 AND o.session_key = ?2
                   AND o.history_sequence <= ?3 AND o.scope = 'session'
                   AND o.kind_code IN (?4, ?5, ?6)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations AS correction
                       WHERE correction.source_key = o.source_key
                         AND correction.event_id = o.event_id
                         AND correction.revision > o.revision
                         AND correction.history_sequence <= ?3)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_retired_observations AS retired
                       WHERE retired.source_id = ?7 AND retired.event_id = o.event_id
                         AND retired.revision > o.revision)
                   AND (o.observed_at_unix_ns, o.event_id, o.revision) < (?8, ?9, ?10)
                 ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                 LIMIT ?11",
            )?;
            let rows = statement.query_map(
                params![
                    source_key,
                    session_key,
                    sequence,
                    v2_kind::KIND_CODE_LIFECYCLE,
                    v2_kind::KIND_CODE_NATIVE_REQUEST,
                    v2_kind::KIND_CODE_PERMISSION_DECISION,
                    source_id,
                    before_time,
                    before_event,
                    before_revision,
                    REQUEST_PROJECTION_PAGE_ROWS as i64
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, Option<i64>>(9)?,
                    ))
                },
            )?;
            for row in rows {
                raw_rows.push(row?);
            }
        } else {
            let mut statement = connection.prepare_cached(
                "SELECT o.event_id, o.revision, o.worker_id, o.turn_id, o.operation_id,
                        o.observed_at_unix_ns, length(CAST(o.kind_json AS BLOB)),
                        o.kind_json, o.kind_code, o.state_code
                 FROM agenturm_observations AS o
                 INDEXED BY agenturm_observations_by_session
                 WHERE o.source_key = ?1 AND o.session_key = ?2
                   AND o.history_sequence <= ?3 AND o.scope = 'session'
                   AND o.kind_code IN (?4, ?5, ?6)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations AS correction
                       WHERE correction.source_key = o.source_key
                         AND correction.event_id = o.event_id
                         AND correction.revision > o.revision
                         AND correction.history_sequence <= ?3)
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_retired_observations AS retired
                       WHERE retired.source_id = ?7 AND retired.event_id = o.event_id
                         AND retired.revision > o.revision)
                 ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                 LIMIT ?8",
            )?;
            let rows = statement.query_map(
                params![
                    source_key,
                    session_key,
                    sequence,
                    v2_kind::KIND_CODE_LIFECYCLE,
                    v2_kind::KIND_CODE_NATIVE_REQUEST,
                    v2_kind::KIND_CODE_PERMISSION_DECISION,
                    source_id,
                    REQUEST_PROJECTION_PAGE_ROWS as i64
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, Option<i64>>(9)?,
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
            kind_length,
            kind_json,
            kind_code,
            state_code,
        ) in raw_rows
        {
            if kind_length < 0 || kind_length as usize > MAX_KIND_JSON_BYTES {
                return Err(StoreError::Invalid(
                    "stored observation kind exceeds byte limit",
                ));
            }
            if kind_json.len() != kind_length as usize {
                return Err(StoreError::Invalid(
                    "stored observation kind length is invalid",
                ));
            }
            let kind = v2_kind::decode_kind_fields(kind_code, state_code, &kind_json)
                .map_err(|_| StoreError::Invalid("stored observation kind is invalid"))?;
            let revision = u32::try_from(revision)
                .map_err(|_| StoreError::Invalid("stored revision is invalid"))?;
            let observed_at_unix_ns = u64::try_from(observed_at)
                .map_err(|_| StoreError::Invalid("stored timestamp is invalid"))?;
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
                observed_at_unix_ns,
                kind,
            });
            last_key = Some((observed_at, event_id, i64::from(revision)));
        }
        if row_count < REQUEST_PROJECTION_PAGE_ROWS {
            break;
        }
        before = last_key;
        if before.is_none() {
            break;
        }
    }
    Ok(observations)
}

fn decode_session_bytes(bytes: &[u8]) -> Result<String> {
    let value = std::str::from_utf8(bytes)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?
        .to_owned();
    v2_identity::validate_session_id(&value)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
    Ok(value)
}

fn map_admission_error(error: AdmissionError) -> StoreError {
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
        _ => StoreError::Invalid("compact attention read failed"),
    }
}

fn map_identity_error(error: IdentityError) -> StoreError {
    match error {
        IdentityError::Sqlite(error) => StoreError::Sqlite(error),
        IdentityError::InvalidSourceId => StoreError::Invalid("source ID"),
        IdentityError::InvalidSessionId => StoreError::Invalid("session ID"),
        _ => StoreError::Invalid("stored session identity is invalid"),
    }
}

fn with_read_fence<T>(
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
