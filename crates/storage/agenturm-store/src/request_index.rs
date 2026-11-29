//! Receipt-versioned pending requests derived exclusively from retained observations.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::retained_history::HistoryProjection;
use rusqlite::{Connection, OptionalExtension, params};

use crate::request_projection::{ProjectedRequest, pending_requests};
use crate::{
    MAX_DURABLE_SNAPSHOT_OBSERVATIONS, ObservationQuery, Result, Store, StoreError, TraceLink,
};

const INDEX_TABLE: &str = "CREATE TABLE agenturm_request_index (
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
)";
const ACTIVE_INDEX: &str = "CREATE UNIQUE INDEX agenturm_request_index_active
    ON agenturm_request_index (source_id, session_id, event_id) WHERE valid_until IS NULL";
const CLOSED_INDEX: &str = "CREATE INDEX agenturm_request_index_closed
    ON agenturm_request_index (valid_until) WHERE valid_until IS NOT NULL";
const STATE_TABLE: &str = "CREATE TABLE agenturm_request_index_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    ready INTEGER NOT NULL CHECK (ready IN (0, 1)),
    cursor_source_id TEXT,
    cursor_session_id TEXT,
    CHECK ((cursor_source_id IS NULL) = (cursor_session_id IS NULL))
)";

/// Caller owns schema installation and its transaction.
pub(super) fn install(connection: &Connection, fresh: bool) -> Result<()> {
    connection.execute_batch(&format!(
        "{INDEX_TABLE};\n{ACTIVE_INDEX};\n{CLOSED_INDEX};\n{STATE_TABLE};"
    ))?;
    connection.execute(
        "INSERT INTO agenturm_request_index_state (singleton, ready) VALUES (1, ?1)",
        [fresh],
    )?;
    Ok(())
}

pub(super) fn validate_schema(connection: &Connection) -> Result<()> {
    for (name, expected) in [
        ("agenturm_request_index", INDEX_TABLE),
        ("agenturm_request_index_active", ACTIVE_INDEX),
        ("agenturm_request_index_closed", CLOSED_INDEX),
        ("agenturm_request_index_state", STATE_TABLE),
    ] {
        let sql: Option<String> = connection
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if sql.as_deref() != Some(expected) {
            return Err(StoreError::UnrecognizedDatabase);
        }
    }
    let initialized = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM agenturm_request_index_state WHERE singleton=1)",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !initialized {
        return Err(StoreError::UnrecognizedDatabase);
    }
    Ok(())
}

/// Include superseded retained revisions: a correction may move a transition
/// to a different session, or make it stop being a transition altogether.
/// Call after staging admitted rows (or before deleting rows for retention).
pub(super) fn affected_sessions(
    connection: &Connection,
    source: &str,
    events: &[&str],
) -> Result<Vec<(String, String)>> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare_cached(
        "SELECT DISTINCT observation.session_id
         FROM json_each(?2) AS event
         CROSS JOIN agenturm_observations AS observation
         WHERE observation.source_id=?1 AND observation.event_id=event.value
           AND observation.scope='session' AND observation.session_id IS NOT NULL
           AND json_extract(observation.kind_json,'$.kind')
               IN ('lifecycle','native_request','permission_decision')
         ORDER BY observation.session_id",
    )?;
    let sessions = statement
        .query_map(params![source, serde_json::to_string(events)?], |row| {
            Ok((source.to_owned(), row.get(0)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(sessions)
}

#[derive(PartialEq, Eq)]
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

/// Rebuild at the current receipt head, inside the admission or retention
/// transaction. Intervals are half-open: [valid_from, valid_until).
pub(super) fn rebuild(
    connection: &Connection,
    keys: &[(String, String)],
    sequence: i64,
) -> Result<()> {
    for (source, session) in keys.iter().collect::<BTreeSet<_>>() {
        rebuild_session(connection, source, session, sequence)?;
    }
    Ok(())
}

fn rebuild_session(
    connection: &Connection,
    source: &str,
    session: &str,
    sequence: i64,
) -> Result<()> {
    let mut query = ObservationQuery::latest(MAX_DURABLE_SNAPSHOT_OBSERVATIONS);
    query.harness_id = Some(source.into());
    query.session_id = Some(session.into());
    let mut observations = Vec::new();
    loop {
        let page = Store::query_history_in(
            connection,
            &query,
            None,
            None,
            TraceLink::Projected(&HistoryProjection::RequestTransitions),
            None,
            false,
        )?;
        query.before = page.older_position();
        query.snapshot_id = Some(page.snapshot_id);
        observations.extend(page.observations);
        if query.before.is_none() {
            break;
        }
    }
    let mut next = pending_requests(&observations)
        .into_iter()
        .map(IndexedRequest::from_projected)
        .collect::<Result<BTreeMap<_, _>>>()?;
    let current = connection
        .prepare_cached(
            "SELECT event_id, revision, observed_at_unix_ns, turn_id, worker_id,
                kind, reason, request_id, valid_from
         FROM agenturm_request_index
         WHERE source_id=?1 AND session_id=?2 AND valid_until IS NULL",
        )?
        .query_map(params![source, session], |row| {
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
            // Retention can invalidate a row at the very head that opened it.
            // No readable snapshot can see an empty interval.
            connection
                .prepare_cached(
                    "DELETE FROM agenturm_request_index
                 WHERE source_id=?1 AND session_id=?2 AND event_id=?3 AND valid_from=?4",
                )?
                .execute(params![source, session, event, start])?;
        } else {
            connection
                .prepare_cached(
                    "UPDATE agenturm_request_index SET valid_until=?5
                 WHERE source_id=?1 AND session_id=?2 AND event_id=?3 AND valid_from=?4",
                )?
                .execute(params![source, session, event, start, sequence])?;
        }
    }
    let mut insert = connection.prepare_cached(
        "INSERT INTO agenturm_request_index
         (source_id, session_id, event_id, revision, observed_at_unix_ns, turn_id, worker_id,
          kind, reason, request_id, valid_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    for (event, row) in next {
        insert.execute(params![
            source,
            session,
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

/// The retention barrier makes every earlier receipt sequence unreadable.
pub(super) fn discard_old_intervals(connection: &Connection, sequence: i64) -> Result<()> {
    connection.execute(
        "DELETE FROM agenturm_request_index WHERE valid_until<=?1",
        [sequence],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retention::{prune_in, receipt_head};
    use agenturm_kernel::{
        ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationStore,
    };

    fn pause(id: &str, session: &str, turn: &str, timestamp: u64) -> Observation {
        let mut identity = ObservationIdentity::session(session);
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: ExtensionId::parse("codex").unwrap(),
            event_id: id.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Lifecycle {
                state: "paused".into(),
                reason_code: Some("codex_approval_request".into()),
            },
        }
    }

    type Interval = (String, String, u32, i64, Option<i64>);

    fn intervals(connection: &Connection) -> Vec<Interval> {
        connection
            .prepare(
                "SELECT session_id, event_id, revision, valid_from, valid_until
             FROM agenturm_request_index ORDER BY session_id, event_id, valid_from",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn readiness_is_initialized_and_validated() {
        for fresh in [true, false] {
            let connection = Connection::open_in_memory().unwrap();
            install(&connection, fresh).unwrap();
            validate_schema(&connection).unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT ready, cursor_source_id, cursor_session_id
                 FROM agenturm_request_index_state WHERE singleton=1",
                        [],
                        |row| Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?
                        )),
                    )
                    .unwrap(),
                (fresh, None, None)
            );
            connection
                .execute("DELETE FROM agenturm_request_index_state", [])
                .unwrap();
            assert!(matches!(
                validate_schema(&connection),
                Err(StoreError::UnrecognizedDatabase)
            ));
        }
    }

    #[test]
    fn correction_intervals_rollback_replay_and_prune_at_the_same_head() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .commit(
                "codex",
                None,
                "first",
                &[
                    pause("move", "old", "one", 10),
                    pause("stay", "old", "two", 30),
                ],
            )
            .unwrap();
        let first = receipt_head(&store.connection).unwrap();
        let stay: Interval = ("old".into(), "stay".into(), 0, first, None);
        let initial = vec![("old".into(), "move".into(), 0, first, None), stay.clone()];
        assert_eq!(intervals(&store.connection), initial);

        let mut correction = pause("move", "new", "one", 20);
        correction.revision = 1;
        let correction = &[correction];
        store
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER reject_cursor BEFORE INSERT ON agenturm_source_state
             BEGIN SELECT RAISE(ABORT, 'test rollback'); END;",
            )
            .unwrap();
        assert!(
            store
                .commit("codex", Some("first"), "second", correction)
                .is_err()
        );
        assert_eq!(receipt_head(&store.connection).unwrap(), first);
        assert_eq!(intervals(&store.connection), initial);
        store
            .connection
            .execute_batch("DROP TRIGGER reject_cursor")
            .unwrap();

        store
            .commit("codex", Some("first"), "second", correction)
            .unwrap();
        let second = receipt_head(&store.connection).unwrap();
        assert!(second > first);
        assert_eq!(
            affected_sessions(&store.connection, "codex", &["move", "move"]).unwrap(),
            vec![
                ("codex".to_owned(), "new".to_owned()),
                ("codex".to_owned(), "old".to_owned())
            ]
        );
        let corrected = vec![
            ("new".into(), "move".into(), 1, second, None),
            ("old".into(), "move".into(), 0, first, Some(second)),
            stay.clone(),
        ];
        assert_eq!(intervals(&store.connection), corrected);
        assert!(
            store
                .commit("codex", Some("first"), "second", correction)
                .unwrap()
                .replay
        );
        assert_eq!(intervals(&store.connection), corrected);

        let transaction = store.connection.transaction().unwrap();
        assert_eq!(prune_in(&transaction, 21).unwrap().removed_observations, 2);
        transaction.commit().unwrap();
        assert_eq!(receipt_head(&store.connection).unwrap(), second);
        assert_eq!(intervals(&store.connection), vec![stay]);
    }
}
