//! The catalog is an online materialized aggregate, not a schema migration scan.
//!
//! While building, it represents (1) legacy rows through the committed scan
//! position plus (2) all rows admitted after the starting receipt watermark.
//! Admissions only add to (2), the backfill only adds to (1), and retention
//! rebuilds touched keys from the same union of surviving rows.

use crate::{Result, Store, StoreError, retention};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter, types::Value,
};
use std::collections::BTreeMap;

const MAX_BACKFILL_ROWS: usize = 4096;

// The legacy session index already has these columns, with SQLite's appended
// rowid breaking ties across sources. No new observation index build is needed.
// Store operations never renumber observation rowids; SQLite backup preserves
// them too. Insertions can reuse deleted rowids, but not their receipt sequence.
const KEY: [&str; 5] = [
    "session_id",
    "observed_at_unix_ns",
    "event_id",
    "revision",
    "rowid",
];
type Position = (String, i64, String, i64, i64);

pub(crate) const ACTIVITY_INDEX: &str = "CREATE INDEX agenturm_session_summaries_by_activity
    ON agenturm_session_summaries (last_activity_unix_ns DESC, source_id DESC, session_id DESC)";
pub(crate) const SUMMARY_TABLE: &str = "CREATE TABLE agenturm_session_summaries (
    source_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    last_activity_unix_ns INTEGER NOT NULL,
    observation_count INTEGER NOT NULL CHECK (observation_count > 0),
    latest_sequence INTEGER NOT NULL,
    PRIMARY KEY (source_id, session_id)
)";
const STATE_TABLE: &str = "CREATE TABLE agenturm_session_catalog_state (
    singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
    ready INTEGER NOT NULL CHECK (ready IN (0, 1)),
    legacy_watermark INTEGER NOT NULL,
    position TEXT,
    end_position TEXT,
    CHECK (ready = 1 OR end_position IS NOT NULL)
)";

pub(crate) fn install(connection: &Connection) -> Result<()> {
    connection.execute_batch(SUMMARY_TABLE)?;
    connection.execute_batch(ACTIVITY_INDEX)?;
    connection.execute_batch(STATE_TABLE)?;
    // Capture a fixed end, so new admissions do not move the finish line.
    // On a new database this indexed edge lookup simply returns no rows.
    let end = connection
        .query_row(
            "SELECT session_id, observed_at_unix_ns, event_id, revision, rowid
             FROM agenturm_observations INDEXED BY agenturm_observations_by_session
             WHERE session_id IS NOT NULL
             ORDER BY session_id DESC, observed_at_unix_ns DESC, event_id DESC, revision DESC, rowid DESC
             LIMIT 1",
            [],
            read_position,
        )
        .optional()?;
    connection.execute(
        "INSERT INTO agenturm_session_catalog_state VALUES (1, ?1, ?2, NULL, ?3)",
        params![
            end.is_none(),
            retention::receipt_head(connection)?,
            end.map(|key| serde_json::to_string(&key)).transpose()?,
        ],
    )?;
    Ok(())
}

pub(crate) fn validate_schema(connection: &Connection) -> Result<()> {
    for (name, expected) in [
        ("agenturm_session_summaries", SUMMARY_TABLE),
        ("agenturm_session_summaries_by_activity", ACTIVITY_INDEX),
        ("agenturm_session_catalog_state", STATE_TABLE),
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
    Ok(())
}

pub(crate) fn is_ready(connection: &Connection) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT ready FROM agenturm_session_catalog_state WHERE singleton=1",
        [],
        |row| row.get(0),
    )?)
}

struct BuildState {
    legacy_watermark: i64,
    position: Option<Position>,
    end: Position,
}

fn build_state(connection: &Connection) -> Result<Option<BuildState>> {
    let (ready, legacy_watermark, position, end): (bool, i64, Option<String>, Option<String>) =
        connection.query_row(
            "SELECT ready, legacy_watermark, position, end_position
             FROM agenturm_session_catalog_state WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    if ready {
        return Ok(None);
    }
    Ok(Some(BuildState {
        legacy_watermark,
        position: position.as_deref().map(serde_json::from_str).transpose()?,
        end: serde_json::from_str(end.as_deref().ok_or(StoreError::UnrecognizedDatabase)?)?,
    }))
}

/// Progress from one committed maintenance transaction. Once ready, readers
/// use the catalog for snapshots at the current head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionCatalogBackfill {
    /// Number of observation index entries consumed by this step.
    pub visited_observations: usize,
    pub ready: bool,
}

impl Store {
    /// Advance the catalog build by at most `row_budget` observation rows in a
    /// single writer transaction (`1..=4096`). Call from the live writer's
    /// maintenance loop, allowing admissions between steps; no work is needed
    /// after readiness. Reopening or restoring the store resumes from the
    /// last committed step. This must not run on an archive reader.
    pub fn backfill_session_catalog(
        &mut self,
        row_budget: usize,
    ) -> Result<SessionCatalogBackfill> {
        if !(1..=MAX_BACKFILL_ROWS).contains(&row_budget) {
            return Err(StoreError::Invalid(
                "session catalog backfill budget must be 1..=4096",
            ));
        }
        if self.connection.is_readonly(rusqlite::MAIN_DB)? {
            return Err(StoreError::Invalid(
                "session catalog backfill requires a writable store",
            ));
        }
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::WriterLease(std::io::Error::other(
                "session catalog backfill requires a writer lease",
            )));
        }
        self.verify_write_admission()?;
        // A ready catalog needs no writer lock. Readiness is monotonic.
        if is_ready(&self.connection)? {
            return Ok(SessionCatalogBackfill {
                visited_observations: 0,
                ready: true,
            });
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let progress = advance(&transaction, row_budget)?;
        transaction.commit()?;
        Ok(progress)
    }
}

fn read_position(row: &rusqlite::Row<'_>) -> rusqlite::Result<Position> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn advance(connection: &Connection, row_budget: usize) -> Result<SessionCatalogBackfill> {
    let Some(state) = build_state(connection)? else {
        return Ok(SessionCatalogBackfill {
            visited_observations: 0,
            ready: true,
        });
    };
    let mut deltas = BTreeMap::<(String, String), Delta>::new();
    let rows = next_rows(connection, state.position.as_ref(), row_budget)?;
    let ready = rows.len() < row_budget || rows.last().is_some_and(|row| row.0 >= state.end);
    for (key, source, sequence) in &rows {
        if key > &state.end {
            break;
        }
        if *sequence <= state.legacy_watermark {
            let delta = deltas.entry((source.clone(), key.0.clone())).or_default();
            delta.observe(key.1);
            delta.sequence = delta.sequence.max(*sequence);
        }
    }
    add_deltas(
        connection,
        deltas
            .into_iter()
            .map(|((source, session), delta)| (source, session, delta)),
    )?;
    connection.execute(
        "UPDATE agenturm_session_catalog_state SET ready=?1, position=?2,
            end_position=CASE WHEN ?1 THEN NULL ELSE end_position END WHERE singleton=1",
        params![
            ready,
            if ready {
                None
            } else {
                rows.last()
                    .map(|row| serde_json::to_string(&row.0))
                    .transpose()?
            }
        ],
    )?;
    Ok(SessionCatalogBackfill {
        visited_observations: rows.len(),
        ready,
    })
}

fn next_rows(
    connection: &Connection,
    position: Option<&Position>,
    limit: usize,
) -> Result<Vec<(Position, String, i64)>> {
    #[cfg(test)]
    super::tests::reset_backfill_work();
    let mut rows = Vec::with_capacity(limit);
    let values = position.map(|p| {
        [
            Value::from(p.0.clone()),
            p.1.into(),
            Value::from(p.2.clone()),
            p.3.into(),
            p.4.into(),
        ]
    });
    // Use disjoint index seeks from the innermost tie to the next session.
    // An implicit rowid in a row-value inequality is not a reliable seek;
    // SQLite can otherwise rescan the tied prefix on every maintenance tick.
    for depth in (0..if position.is_some() { KEY.len() } else { 1 }).rev() {
        let predicate = if position.is_some() {
            let mut terms: Vec<_> = KEY[..depth]
                .iter()
                .enumerate()
                .map(|(i, col)| format!("o.{col}=?{}", i + 1))
                .collect();
            terms.push(format!("o.{}>?{}", KEY[depth], depth + 1));
            terms.join(" AND ")
        } else {
            "o.session_id IS NOT NULL".into()
        };
        let sql = format!(
            "SELECT o.session_id, o.observed_at_unix_ns, o.event_id, o.revision, o.rowid, o.source_id, h.sequence
             FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
             CROSS JOIN agenturm_history_batches AS h ON h.request_id=o.request_id
             WHERE {predicate}
             ORDER BY o.session_id, o.observed_at_unix_ns, o.event_id, o.revision, o.rowid
             LIMIT ?{}",
            if position.is_some() { depth + 2 } else { 1 },
        );
        let mut statement = connection.prepare_cached(&sql)?;
        #[cfg(test)]
        super::tests::clear_status(&statement);
        let budget = Value::from((limit - rows.len()) as i64);
        let args = values
            .as_ref()
            .map(|args| &args[..=depth])
            .unwrap_or_default();
        let batch = statement.query_map(params_from_iter(args.iter().chain([&budget])), |row| {
            Ok((read_position(row)?, row.get(5)?, row.get(6)?))
        })?;
        for row in batch {
            rows.push(row?);
        }
        #[cfg(test)]
        super::tests::record_backfill_work(&statement);
        if rows.len() == limit {
            break;
        }
    }
    Ok(rows)
}

#[derive(Default)]
pub(crate) struct Delta {
    count: i64,
    timestamp: i64,
    sequence: i64,
}

impl Delta {
    pub(crate) fn observe(&mut self, timestamp: i64) {
        self.count += 1;
        self.timestamp = self.timestamp.max(timestamp);
    }

    pub(crate) fn with_sequence(mut self, sequence: i64) -> Self {
        self.sequence = sequence;
        self
    }
}

pub(crate) fn add_deltas(
    connection: &Connection,
    deltas: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>, Delta)>,
) -> Result<()> {
    let mut deltas = deltas.into_iter().peekable();
    if deltas.peek().is_none() {
        return Ok(());
    }
    let mut upsert = connection.prepare_cached(
        "INSERT INTO agenturm_session_summaries
            (source_id, session_id, last_activity_unix_ns, observation_count, latest_sequence)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(source_id, session_id) DO UPDATE SET
            last_activity_unix_ns=max(last_activity_unix_ns, excluded.last_activity_unix_ns),
            observation_count=observation_count + excluded.observation_count,
            latest_sequence=max(latest_sequence, excluded.latest_sequence)",
    )?;
    for (source, session, delta) in deltas {
        upsert.execute(params![
            source.as_ref(),
            session.as_ref(),
            delta.timestamp,
            delta.count,
            delta.sequence
        ])?;
    }
    Ok(())
}

pub(crate) fn recompute_removed_keys(
    connection: &Connection,
    keys: &[(String, String)],
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let state = build_state(connection)?;
    let covered_through = state.as_ref().and_then(|state| state.position.as_ref());
    let filter = if state.is_none() {
        ""
    } else if covered_through.is_none() {
        "AND h.sequence > ?3"
    } else {
        "AND (h.sequence > ?3 OR
           (o.session_id, o.observed_at_unix_ns, o.event_id, o.revision, o.rowid) <= (?4, ?5, ?6, ?7, ?8))"
    };
    let mut recompute = connection.prepare_cached(&format!(
        "SELECT COUNT(*), MAX(o.observed_at_unix_ns), MAX(h.sequence)
         FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
         CROSS JOIN agenturm_history_batches AS h ON h.request_id=o.request_id
         WHERE o.session_id=?2 AND o.source_id=?1 {filter}",
    ))?;
    let mut update = connection.prepare_cached(
        "UPDATE agenturm_session_summaries SET observation_count=?3,
            last_activity_unix_ns=?4, latest_sequence=?5 WHERE source_id=?1 AND session_id=?2",
    )?;
    let mut delete = connection.prepare_cached(
        "DELETE FROM agenturm_session_summaries WHERE source_id=?1 AND session_id=?2",
    )?;
    for (source, session) in keys {
        let read = |row: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, Option<i64>, Option<i64>)> {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        };
        let (count, time, sequence) = match (&state, covered_through) {
            (None, _) => recompute.query_row(params![source, session], read)?,
            (Some(state), None) => {
                recompute.query_row(params![source, session, state.legacy_watermark], read)?
            }
            (Some(state), Some((s, t, e, v, r))) => recompute.query_row(
                params![source, session, state.legacy_watermark, s, t, e, v, r],
                read,
            )?,
        };
        if count == 0 {
            delete.execute(params![source, session])?;
        } else {
            // Deletion cannot create a key: the scanned prefix and live rows
            // were already accounted for before the prune.
            update.execute(params![source, session, count, time, sequence])?;
        }
    }
    Ok(())
}
