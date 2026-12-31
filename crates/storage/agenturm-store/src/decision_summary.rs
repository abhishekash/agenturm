//! Bounded, indexed decision Home summaries and observation windows.
//!
//! The decision Home needs a fast first page from durable session, lifecycle
//! and pending-request facts without reading 500 observations for every one of
//! its 24 sessions. These reads reuse the existing sparse lifecycle indexes and
//! the session observation index; they add no schema, cache or retention state.
//!
//! - [`Store::query_decision_summary`] returns bounded, exact recorded
//!   lifecycle observations for an explicit list of source/session keys at one
//!   snapshot. It never reads unrelated observation kinds.
//! - [`Store::query_decision_observation_window`] returns the bounded decision
//!   evidence inside the same newest-`limit` observation window a full page
//!   already uses, together with exact page counts and continuation position.
//!   Unrelated telemetry/payload rows are filtered before decoding.
//!
//! Both queries are snapshot-pinned, validate every identity, bind the whole
//! bounded key list through fixed prepared statements (no observation
//! fan-out), and return `None` for storage formats that do not provide these
//! indexes so callers can use their existing bounded read path.

use std::collections::BTreeMap;

use agenturm_kernel::{
    ExtensionId, Observation, ObservationIdentity, ObservationKind, ObservationPosition,
    ObservationScope, ReadSnapshot,
};
use rusqlite::params_from_iter;
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};

use super::{
    MAX_SESSION_KEY_BYTES, MAX_SOURCE_ID_BYTES, OBSERVATION_CORRECTIONS_KEY, Result, SessionKey,
    Store, StoreError, StoreFormat, retention, validate_identifier,
};

/// Maximum number of sessions accepted by one decision Home query.
pub const MAX_DECISION_SESSIONS: usize = 24;
/// Maximum retained lifecycle facts returned for one session by the summary.
pub const MAX_DECISION_LIFECYCLES_PER_SESSION: usize = 64;
/// Maximum observation window accepted for a full decision page.
pub const MAX_DECISION_OBSERVATION_WINDOW: usize = 500;

/// Observation kinds that can contribute to a decision, verification,
/// lifecycle, revision, incident or latest-action fact. Telemetry, usage,
/// cost, metrics, traces and internal reviews cannot and stay out of decoded
/// page rows.
const DECISION_KINDS_SQL: &str = "('session_started','session_ended','activity','tool','file_edit','file_change','mcp_call','native_request','permission_decision','lifecycle','check','pull_request_raised','relationship','worker_spawn','worker_launch','message','diagnostic','artifact_revision')";

/// Stable compact C04 kind codes matching [`DECISION_KINDS_SQL`].
const DECISION_KIND_CODES_SQL: &str = "(1,2,4,5,6,9,10,11,14,17,18,19,21,22,24,29,30,31)";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionSummaryQuery {
    pub sessions: Vec<SessionKey>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub lifecycle_limit: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionSummarySession {
    pub harness_id: String,
    pub session_id: String,
    /// Exact recorded lifecycle observations in chronological order.
    pub lifecycles: Vec<Observation>,
    pub lifecycles_truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionSummaryPage {
    pub snapshot_id: ReadSnapshot,
    pub sessions: Vec<DecisionSummarySession>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionWindowQuery {
    pub sessions: Vec<SessionKey>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub limit: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionWindowSession {
    pub harness_id: String,
    pub session_id: String,
    /// Number of visible current-revision rows in the newest bounded window.
    pub loaded: usize,
    pub has_more: bool,
    /// Oldest row in the returned window when `has_more` is true; matches the
    /// full observation-page continuation position.
    pub oldest_page: Option<ObservationPosition>,
    /// Exact-row count per owner within the bounded window for workers that
    /// have at least one decision-relevant row returned here.
    pub worker_counts: BTreeMap<Option<String>, usize>,
    /// Decision-relevant rows in chronological order.
    pub observations: Vec<Observation>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionWindowPage {
    pub snapshot_id: ReadSnapshot,
    pub sessions: Vec<DecisionWindowSession>,
}

impl Store {
    /// Read bounded indexed lifecycle facts for the explicit session keys.
    ///
    /// The observation table is queried through the sparse
    /// lifecycle/relationship index in one statement. Compact stores resolve
    /// their dictionary keys inside the same read fence.
    pub fn query_decision_summary(
        &self,
        query: &DecisionSummaryQuery,
    ) -> Result<Option<DecisionSummaryPage>> {
        if query.sessions.len() > MAX_DECISION_SESSIONS
            || !(1..=MAX_DECISION_LIFECYCLES_PER_SESSION).contains(&query.lifecycle_limit)
        {
            return Err(StoreError::Invalid(
                "invalid decision summary scope or limit",
            ));
        }
        let keys = validate_keys(&query.sessions)?;
        if self.format == StoreFormat::Compact {
            return self.query_compact_decision_summary(query, &keys);
        }
        let transaction = self.connection.unchecked_transaction()?;
        let (snapshot_id, watermark, current) =
            retention::resolve_read_snapshot_with_currentness(&transaction, query.snapshot_id)?;
        if keys.is_empty() {
            transaction.commit()?;
            return Ok(Some(DecisionSummaryPage {
                snapshot_id,
                sessions: Vec::new(),
            }));
        }
        let retired_empty = transaction.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM agenturm_retired_observations)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        // New stores record monotonic "0" until any observation with a
        // positive revision is admitted. Older stores omit the key and keep
        // the per-candidate correction probe; once a correction is admitted
        // the key is "1" forever, so only stores created before corrections
        // were recorded pay the probe without needing one.
        let corrections_absent = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM agenturm_store_meta WHERE key = ?1 AND value = '0')",
            [OBSERVATION_CORRECTIONS_KEY],
            |row| row.get::<_, bool>(0),
        )?;
        let sql = if retired_empty && corrections_absent {
            if current {
                CURRENT_SUMMARY_SQL_NO_CORRECTIONS
            } else {
                PINNED_SUMMARY_SQL_NO_CORRECTIONS
            }
        } else {
            match (current, retired_empty) {
                (true, true) => CURRENT_SUMMARY_SQL_NO_RETIRED,
                (true, false) => CURRENT_SUMMARY_SQL,
                (false, true) => PINNED_SUMMARY_SQL_NO_RETIRED,
                (false, false) => PINNED_SUMMARY_SQL,
            }
        };
        // One fixed statement is prepared once and seeks each explicit
        // session through the sparse lifecycle index. On a current snapshot
        // every visible observation belongs to a batch at or below the head,
        // so the history-batch rechecks are provably redundant; pinned
        // snapshots and nonempty retirement tables keep the full checks.
        let mut statement = transaction.prepare(sql)?;
        let bound = query.lifecycle_limit as i64 + 1;
        let mut sessions = Vec::with_capacity(keys.len());
        for key in &keys {
            let map = |row: &rusqlite::Row<'_>| {
                Ok(SummaryRow {
                    branch: 0,
                    event_id: row.get(0)?,
                    revision: row.get(1)?,
                    scope: row.get(2)?,
                    worker_id: row.get(3)?,
                    turn_id: row.get(4)?,
                    operation_id: row.get(5)?,
                    observed_at_unix_ns: row.get(6)?,
                    kind_json: row.get(7)?,
                })
            };
            let rows = if current {
                statement.query_map(
                    rusqlite::params![key.harness_id.as_str(), key.session_id.as_str(), bound],
                    map,
                )?
            } else {
                statement.query_map(
                    rusqlite::params![
                        key.harness_id.as_str(),
                        key.session_id.as_str(),
                        watermark,
                        bound
                    ],
                    map,
                )?
            };
            let mut rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            let truncated = rows.len() > query.lifecycle_limit;
            rows.truncate(query.lifecycle_limit);
            rows.reverse();
            let mut lifecycles = Vec::with_capacity(rows.len());
            for row in rows {
                lifecycles.push(decode_observation(
                    key,
                    row.event_id,
                    row.revision,
                    row.scope,
                    row.worker_id,
                    row.turn_id,
                    row.operation_id,
                    row.observed_at_unix_ns,
                    row.kind_json,
                )?);
            }
            sessions.push(DecisionSummarySession {
                harness_id: key.harness_id.clone(),
                session_id: key.session_id.clone(),
                lifecycles,
                lifecycles_truncated: truncated,
            });
        }
        drop(statement);
        transaction.commit()?;
        Ok(Some(DecisionSummaryPage {
            snapshot_id,
            sessions,
        }))
    }

    fn query_compact_decision_summary(
        &self,
        query: &DecisionSummaryQuery,
        keys: &[SessionKey],
    ) -> Result<Option<DecisionSummaryPage>> {
        let transaction = self.connection.unchecked_transaction()?;
        let (snapshot_id, watermark) =
            crate::v2_admission::resolve_compact_snapshot(&transaction, query.snapshot_id)
                .map_err(map_compact_admission_error)?;
        if keys.is_empty() {
            transaction.commit()?;
            return Ok(Some(DecisionSummaryPage {
                snapshot_id,
                sessions: Vec::new(),
            }));
        }
        let encoded = serde_json::to_string(keys)?;
        let mut dict = transaction.prepare(
            "WITH requested(harness_id, session_id) AS (
               SELECT json_extract(value, '$.harness_id'), json_extract(value, '$.session_id')
               FROM json_each(?1)
             )
             SELECT r.harness_id, r.session_id, source.source_key, session.session_key
             FROM requested AS r
             JOIN agenturm_v2_source_keys AS source
               ON source.source_id = CAST(r.harness_id AS BLOB)
             JOIN agenturm_v2_session_keys AS session
               ON session.source_key = source.source_key
              AND session.session_id = CAST(r.session_id AS BLOB)",
        )?;
        let mut resolved = BTreeMap::<(String, String), (i64, i64)>::new();
        let rows = dict.query_map([&encoded], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (harness_id, session_id, source_key, session_key) = row?;
            resolved.insert((harness_id, session_id), (source_key, session_key));
        }
        drop(dict);
        let limit_plus_one = query.lifecycle_limit + 1;
        let mut sql = String::new();
        let mut params = Vec::<Value>::new();
        let mut branch_keys: Vec<&SessionKey> = Vec::new();
        for key in keys {
            let Some((source_key, session_key)) =
                resolved.get(&(key.harness_id.clone(), key.session_id.clone()))
            else {
                continue;
            };
            if !branch_keys.is_empty() {
                sql.push_str("\nUNION ALL\n");
            }
            let branch = branch_keys.len();
            branch_keys.push(key);
            sql.push_str(&format!(
                "SELECT {branch} AS branch, s.event_id, s.revision, s.scope, s.worker_id,
                        s.turn_id, s.operation_id, s.observed_at_unix_ns, s.kind_json
                 FROM (
                   SELECT o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                          o.operation_id, o.observed_at_unix_ns, o.kind_json
                   FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
                   WHERE o.source_key = ? AND o.session_key = ?
                     AND o.kind_code IN (9, 19) AND o.kind_code = 9
                     AND o.scope = 'session' AND o.history_sequence <= ?
                     AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations correction
                       WHERE correction.source_key = o.source_key
                         AND correction.event_id = o.event_id
                         AND correction.revision > o.revision
                         AND correction.history_sequence <= ?
                     )
                     AND NOT EXISTS (
                       SELECT 1 FROM agenturm_retired_observations retired
                       WHERE retired.source_id = ?
                         AND retired.event_id = o.event_id
                         AND retired.revision > o.revision
                     )
                   ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                   LIMIT {limit_plus_one}
                 ) AS s"
            ));
            params.push(Value::Integer(*source_key));
            params.push(Value::Integer(*session_key));
            params.push(Value::Integer(watermark));
            params.push(Value::Integer(watermark));
            params.push(Value::Text(key.harness_id.clone()));
        }
        let mut grouped: BTreeMap<usize, Vec<SummaryRow>> = BTreeMap::new();
        if !branch_keys.is_empty() {
            let mut statement = transaction.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(params), |row| {
                Ok(SummaryRow {
                    branch: row.get::<_, i64>(0)?,
                    event_id: row.get(1)?,
                    revision: row.get(2)?,
                    scope: row.get(3)?,
                    worker_id: row.get(4)?,
                    turn_id: row.get(5)?,
                    operation_id: row.get(6)?,
                    observed_at_unix_ns: row.get(7)?,
                    kind_json: row.get(8)?,
                })
            })?;
            for row in rows {
                let row = row?;
                let branch = usize::try_from(row.branch)
                    .map_err(|_| StoreError::Invalid("invalid decision summary branch"))?;
                grouped.entry(branch).or_default().push(row);
            }
        }
        let mut sessions = Vec::with_capacity(keys.len());
        for key in keys {
            let branch = branch_keys.iter().position(|candidate| *candidate == key);
            let mut rows = branch
                .and_then(|branch| grouped.remove(&branch))
                .unwrap_or_default();
            let truncated = rows.len() > query.lifecycle_limit;
            rows.truncate(query.lifecycle_limit);
            rows.reverse();
            let mut lifecycles = Vec::with_capacity(rows.len());
            for row in rows {
                lifecycles.push(decode_observation(
                    key,
                    row.event_id,
                    row.revision,
                    row.scope,
                    row.worker_id,
                    row.turn_id,
                    row.operation_id,
                    row.observed_at_unix_ns,
                    row.kind_json,
                )?);
            }
            sessions.push(DecisionSummarySession {
                harness_id: key.harness_id.clone(),
                session_id: key.session_id.clone(),
                lifecycles,
                lifecycles_truncated: truncated,
            });
        }
        transaction.commit()?;
        Ok(Some(DecisionSummaryPage {
            snapshot_id,
            sessions,
        }))
    }

    /// Read decision-relevant rows inside the bounded newest observation
    /// window for explicit session keys.
    ///
    /// The returned `loaded`/`has_more`/`oldest_page` fields preserve the exact
    /// full-page 500-observation and 501st disclosure contract.
    pub fn query_decision_observation_window(
        &self,
        query: &DecisionWindowQuery,
    ) -> Result<Option<DecisionWindowPage>> {
        if query.sessions.len() > MAX_DECISION_SESSIONS
            || !(1..=MAX_DECISION_OBSERVATION_WINDOW).contains(&query.limit)
        {
            return Err(StoreError::Invalid(
                "invalid decision observation window scope or limit",
            ));
        }
        let keys = validate_keys(&query.sessions)?;
        if self.format == StoreFormat::Compact {
            return self.query_compact_decision_window(query, &keys);
        }
        let transaction = self.connection.unchecked_transaction()?;
        let (snapshot_id, watermark) =
            retention::resolve_read_snapshot(&transaction, query.snapshot_id)?;
        if keys.is_empty() {
            transaction.commit()?;
            return Ok(Some(DecisionWindowPage {
                snapshot_id,
                sessions: Vec::new(),
            }));
        }
        let sql = window_sql(&keys, query.limit);
        let mut params = Vec::<Value>::new();
        for key in &keys {
            params.push(Value::Text(key.harness_id.as_str().to_owned()));
            params.push(Value::Text(key.session_id.clone()));
            params.push(Value::Integer(watermark));
            params.push(Value::Integer(watermark));
        }
        let mut statement = transaction.prepare(&sql)?;
        let rows = statement.query_map(params_from_iter(params), |row| {
            Ok(WindowRow {
                branch: row.get::<_, i64>(0)?,
                event_id: row.get(1)?,
                revision: row.get(2)?,
                scope: row.get(3)?,
                worker_id: row.get(4)?,
                turn_id: row.get(5)?,
                operation_id: row.get(6)?,
                observed_at_unix_ns: row.get(7)?,
                kind_json: row.get::<_, Option<String>>(8)?,
                rank: row.get(9)?,
                page_count: row.get(10)?,
                relevant: row.get::<_, i64>(11)? != 0,
                worker_count: row.get(12)?,
            })
        })?;
        let mut grouped: BTreeMap<usize, Vec<WindowRow>> = BTreeMap::new();
        for row in rows {
            let row = row?;
            let branch = usize::try_from(row.branch)
                .map_err(|_| StoreError::Invalid("invalid decision window branch"))?;
            grouped.entry(branch).or_default().push(row);
        }
        drop(statement);

        let mut sessions = Vec::with_capacity(keys.len());
        for (index, key) in keys.iter().enumerate() {
            let rows = grouped.remove(&index).unwrap_or_default();
            let page_count = rows.iter().map(|row| row.page_count).max().unwrap_or(0);
            let has_more = page_count as usize > query.limit;
            let loaded = if has_more {
                query.limit
            } else {
                page_count as usize
            };
            let mut oldest_page = None;
            let mut worker_counts: BTreeMap<Option<String>, usize> = BTreeMap::new();
            let mut relevant_rows: Vec<(i64, WindowRow)> = Vec::new();
            for row in rows {
                if has_more && row.rank == query.limit as i64 && oldest_page.is_none() {
                    oldest_page = Some(ObservationPosition {
                        observed_at_unix_ns: u64::try_from(row.observed_at_unix_ns)
                            .map_err(|_| StoreError::Invalid("observation timestamp is invalid"))?,
                        harness_id: key.harness_id.clone(),
                        event_id: row.event_id.clone(),
                        revision: u32::try_from(row.revision)
                            .map_err(|_| StoreError::Invalid("observation revision is invalid"))?,
                        snapshot_id,
                    });
                }
                if row.relevant && row.rank <= query.limit as i64 {
                    let worker = row
                        .worker_id
                        .as_deref()
                        .filter(|worker| !worker.is_empty())
                        .map(str::to_owned);
                    let count = usize::try_from(row.worker_count)
                        .map_err(|_| StoreError::Invalid("worker window count is invalid"))?;
                    worker_counts.entry(worker).or_insert(count);
                    relevant_rows.push((row.rank, row));
                }
            }
            // Rank 1 is newest; chronological order is descending rank.
            relevant_rows.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
            let mut observations = Vec::with_capacity(relevant_rows.len());
            for (_, row) in relevant_rows {
                let kind_json = row
                    .kind_json
                    .ok_or(StoreError::Invalid("decision observation kind is missing"))?;
                observations.push(decode_observation(
                    key,
                    row.event_id,
                    row.revision,
                    row.scope,
                    row.worker_id,
                    row.turn_id,
                    row.operation_id,
                    row.observed_at_unix_ns,
                    kind_json,
                )?);
            }
            sessions.push(DecisionWindowSession {
                harness_id: key.harness_id.clone(),
                session_id: key.session_id.clone(),
                loaded,
                has_more,
                oldest_page,
                worker_counts,
                observations,
            });
        }
        transaction.commit()?;
        Ok(Some(DecisionWindowPage {
            snapshot_id,
            sessions,
        }))
    }

    fn query_compact_decision_window(
        &self,
        query: &DecisionWindowQuery,
        keys: &[SessionKey],
    ) -> Result<Option<DecisionWindowPage>> {
        let transaction = self.connection.unchecked_transaction()?;
        let (snapshot_id, watermark) =
            crate::v2_admission::resolve_compact_snapshot(&transaction, query.snapshot_id)
                .map_err(map_compact_admission_error)?;
        if keys.is_empty() {
            transaction.commit()?;
            return Ok(Some(DecisionWindowPage {
                snapshot_id,
                sessions: Vec::new(),
            }));
        }
        let encoded = serde_json::to_string(keys)?;
        let mut dict = transaction.prepare(
            "WITH requested(harness_id, session_id) AS (
               SELECT json_extract(value, '$.harness_id'), json_extract(value, '$.session_id')
               FROM json_each(?1)
             )
             SELECT r.harness_id, r.session_id, source.source_key, session.session_key
             FROM requested AS r
             JOIN agenturm_v2_source_keys AS source
               ON source.source_id = CAST(r.harness_id AS BLOB)
             JOIN agenturm_v2_session_keys AS session
               ON session.source_key = source.source_key
              AND session.session_id = CAST(r.session_id AS BLOB)",
        )?;
        let mut resolved = BTreeMap::<(String, String), (i64, i64)>::new();
        let rows = dict.query_map([&encoded], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (harness_id, session_id, source_key, session_key) = row?;
            resolved.insert((harness_id, session_id), (source_key, session_key));
        }
        drop(dict);
        let limit = query.limit;
        let limit_plus_one = limit + 1;
        let mut ctes = String::new();
        let mut selects = String::new();
        let mut params = Vec::<Value>::new();
        let mut branch_keys: Vec<&SessionKey> = Vec::new();
        for key in keys {
            let Some((source_key, session_key)) =
                resolved.get(&(key.harness_id.clone(), key.session_id.clone()))
            else {
                continue;
            };
            let branch = branch_keys.len();
            if branch > 0 {
                ctes.push_str(",\n");
                selects.push_str("\nUNION ALL\n");
            }
            branch_keys.push(key);
            ctes.push_str(&format!(
                "b{branch} AS (
                   SELECT w.event_id, w.revision, w.scope, w.worker_id, w.turn_id,
                          w.operation_id, w.observed_at_unix_ns, w.kind_json, w.kind_code,
                          ROW_NUMBER() OVER (
                            ORDER BY w.observed_at_unix_ns DESC, w.event_id DESC, w.revision DESC
                          ) AS rank,
                          COUNT(*) OVER () AS page_count,
                          COUNT(*) OVER (PARTITION BY COALESCE(w.worker_id, '')) AS worker_count
                   FROM (
                     SELECT o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                            o.operation_id, o.observed_at_unix_ns, o.kind_json, o.kind_code
                     FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
                     WHERE o.session_key = ? AND o.source_key = ? AND o.scope = 'session'
                       AND o.history_sequence <= ?
                       AND NOT EXISTS (
                         SELECT 1 FROM agenturm_observations correction
                         WHERE correction.source_key = o.source_key
                           AND correction.event_id = o.event_id
                           AND correction.revision > o.revision
                           AND correction.history_sequence <= ?
                       )
                       AND NOT EXISTS (
                         SELECT 1 FROM agenturm_retired_observations retired
                         WHERE retired.source_id = ?
                           AND retired.event_id = o.event_id
                           AND retired.revision > o.revision
                       )
                     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                     LIMIT {limit_plus_one}
                   ) AS w
                 )"
            ));
            selects.push_str(&format!(
                "SELECT {branch} AS branch, event_id, revision, scope, worker_id, turn_id,
                        operation_id, observed_at_unix_ns,
                        CASE WHEN relevant THEN kind_json ELSE NULL END AS kind_json,
                        rank, page_count, relevant, worker_count
                 FROM (
                   SELECT b.event_id, b.revision, b.scope, b.worker_id, b.turn_id,
                          b.operation_id, b.observed_at_unix_ns, b.kind_json, b.rank,
                          b.page_count, b.worker_count,
                          CASE WHEN b.kind_code IN {DECISION_KIND_CODES_SQL}
                               THEN 1 ELSE 0 END AS relevant
                   FROM b{branch} AS b
                 )
                 WHERE relevant = 1 AND rank <= {limit}
                    OR rank = page_count
                    OR rank = {limit}"
            ));
            params.push(Value::Integer(*session_key));
            params.push(Value::Integer(*source_key));
            params.push(Value::Integer(watermark));
            params.push(Value::Integer(watermark));
            params.push(Value::Text(key.harness_id.clone()));
        }
        let mut grouped: BTreeMap<usize, Vec<WindowRow>> = BTreeMap::new();
        if !branch_keys.is_empty() {
            let sql = format!("WITH {ctes}\n{selects}");
            let mut statement = transaction.prepare(&sql)?;
            let rows = statement.query_map(params_from_iter(params), |row| {
                Ok(WindowRow {
                    branch: row.get::<_, i64>(0)?,
                    event_id: row.get(1)?,
                    revision: row.get(2)?,
                    scope: row.get(3)?,
                    worker_id: row.get(4)?,
                    turn_id: row.get(5)?,
                    operation_id: row.get(6)?,
                    observed_at_unix_ns: row.get(7)?,
                    kind_json: row.get::<_, Option<String>>(8)?,
                    rank: row.get(9)?,
                    page_count: row.get(10)?,
                    relevant: row.get::<_, i64>(11)? != 0,
                    worker_count: row.get(12)?,
                })
            })?;
            for row in rows {
                let row = row?;
                let branch = usize::try_from(row.branch)
                    .map_err(|_| StoreError::Invalid("invalid decision window branch"))?;
                grouped.entry(branch).or_default().push(row);
            }
        }
        let mut sessions = Vec::with_capacity(keys.len());
        for key in keys {
            let branch_index = branch_keys.iter().position(|candidate| *candidate == key);
            let rows = branch_index
                .and_then(|branch| grouped.remove(&branch))
                .unwrap_or_default();
            let page_count = rows.iter().map(|row| row.page_count).max().unwrap_or(0);
            let has_more = page_count as usize > limit;
            let loaded = if has_more { limit } else { page_count as usize };
            let mut oldest_page = None;
            let mut worker_counts: BTreeMap<Option<String>, usize> = BTreeMap::new();
            let mut relevant_rows: Vec<(i64, WindowRow)> = Vec::new();
            for row in rows {
                if has_more && row.rank == limit as i64 && oldest_page.is_none() {
                    oldest_page = Some(ObservationPosition {
                        observed_at_unix_ns: u64::try_from(row.observed_at_unix_ns)
                            .map_err(|_| StoreError::Invalid("observation timestamp is invalid"))?,
                        harness_id: key.harness_id.clone(),
                        event_id: row.event_id.clone(),
                        revision: u32::try_from(row.revision)
                            .map_err(|_| StoreError::Invalid("observation revision is invalid"))?,
                        snapshot_id,
                    });
                }
                if row.relevant && row.rank <= limit as i64 {
                    let worker = row
                        .worker_id
                        .as_deref()
                        .filter(|worker| !worker.is_empty())
                        .map(str::to_owned);
                    let count = usize::try_from(row.worker_count)
                        .map_err(|_| StoreError::Invalid("worker window count is invalid"))?;
                    worker_counts.entry(worker).or_insert(count);
                    relevant_rows.push((row.rank, row));
                }
            }
            relevant_rows.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
            let mut observations = Vec::with_capacity(relevant_rows.len());
            for (_, row) in relevant_rows {
                let kind_json = row
                    .kind_json
                    .ok_or(StoreError::Invalid("decision observation kind is missing"))?;
                observations.push(decode_observation(
                    key,
                    row.event_id,
                    row.revision,
                    row.scope,
                    row.worker_id,
                    row.turn_id,
                    row.operation_id,
                    row.observed_at_unix_ns,
                    kind_json,
                )?);
            }
            sessions.push(DecisionWindowSession {
                harness_id: key.harness_id.clone(),
                session_id: key.session_id.clone(),
                loaded,
                has_more,
                oldest_page,
                worker_counts,
                observations,
            });
        }
        transaction.commit()?;
        Ok(Some(DecisionWindowPage {
            snapshot_id,
            sessions,
        }))
    }
}

struct SummaryRow {
    branch: i64,
    event_id: String,
    revision: i64,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: String,
}

struct WindowRow {
    branch: i64,
    event_id: String,
    revision: i64,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: Option<String>,
    rank: i64,
    page_count: i64,
    relevant: bool,
    worker_count: i64,
}

fn validate_keys(keys: &[SessionKey]) -> Result<Vec<SessionKey>> {
    let mut validated = Vec::with_capacity(keys.len());
    for key in keys {
        if key.harness_id.len() > MAX_SOURCE_ID_BYTES
            || key.session_id.len() > MAX_SESSION_KEY_BYTES
        {
            return Err(StoreError::Invalid("decision session key is invalid"));
        }
        validate_identifier(&key.harness_id, MAX_SOURCE_ID_BYTES, "harness ID")?;
        validate_identifier(&key.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
        ExtensionId::parse(key.harness_id.clone())
            .map_err(|_| StoreError::Invalid("harness ID"))?;
        validated.push(key.clone());
    }
    Ok(validated)
}

const CURRENT_SUMMARY_SQL_NO_CORRECTIONS: &str =
    "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?3";

const PINNED_SUMMARY_SQL_NO_CORRECTIONS: &str =
    "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
       AND h.sequence <= ?3
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?4";

const CURRENT_SUMMARY_SQL: &str = "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_observations correction
         WHERE correction.source_id = o.source_id
           AND correction.event_id = o.event_id
           AND correction.revision > o.revision
       )
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_retired_observations retired
         WHERE retired.source_id = o.source_id
           AND retired.event_id = o.event_id
           AND retired.revision > o.revision
       )
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?3";

const CURRENT_SUMMARY_SQL_NO_RETIRED: &str = "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_observations correction
         WHERE correction.source_id = o.source_id
           AND correction.event_id = o.event_id
           AND correction.revision > o.revision
       )
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?3";

const PINNED_SUMMARY_SQL: &str = "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
       AND h.sequence <= ?3
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_observations correction
         JOIN agenturm_history_batches correction_batch
           ON correction_batch.request_id = correction.request_id
         WHERE correction.source_id = o.source_id
           AND correction.event_id = o.event_id
           AND correction.revision > o.revision
           AND correction_batch.sequence <= ?3
       )
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_retired_observations retired
         WHERE retired.source_id = o.source_id
           AND retired.event_id = o.event_id
           AND retired.revision > o.revision
       )
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?4";

const PINNED_SUMMARY_SQL_NO_RETIRED: &str = "SELECT o.event_id, o.revision, o.scope, o.worker_id,
            o.turn_id, o.operation_id, o.observed_at_unix_ns, o.kind_json
     FROM agenturm_observations AS o INDEXED BY agenturm_session_facts_by_kind
     JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
     WHERE o.source_id = ?1 AND o.session_id = ?2 AND o.scope = 'session'
       AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
       AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
       AND h.sequence <= ?3
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_observations correction
         JOIN agenturm_history_batches correction_batch
           ON correction_batch.request_id = correction.request_id
         WHERE correction.source_id = o.source_id
           AND correction.event_id = o.event_id
           AND correction.revision > o.revision
           AND correction_batch.sequence <= ?3
       )
     ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
     LIMIT ?4";

fn window_sql(keys: &[SessionKey], limit: usize) -> String {
    let limit_plus_one = limit + 1;
    let mut ctes = String::new();
    let mut selects = String::new();
    for (index, _) in keys.iter().enumerate() {
        if index > 0 {
            ctes.push_str(",\n");
            selects.push_str("\nUNION ALL\n");
        }
        ctes.push_str(&format!(
            "b{index} AS (
               SELECT w.event_id, w.revision, w.scope, w.worker_id, w.turn_id,
                      w.operation_id, w.observed_at_unix_ns, w.kind_json,
                      ROW_NUMBER() OVER (
                        ORDER BY w.observed_at_unix_ns DESC, w.event_id DESC, w.revision DESC
                      ) AS rank,
                      COUNT(*) OVER () AS page_count,
                      COUNT(*) OVER (PARTITION BY COALESCE(w.worker_id, '')) AS worker_count
               FROM (
                 SELECT o.event_id, o.revision, o.scope, o.worker_id, o.turn_id,
                        o.operation_id, o.observed_at_unix_ns, o.kind_json
                 FROM agenturm_observations AS o INDEXED BY agenturm_observations_by_session
                 JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
                 WHERE o.source_id = ? AND o.session_id = ? AND o.scope = 'session'
                   AND h.sequence <= ?
                   AND NOT EXISTS (
                     SELECT 1 FROM agenturm_observations correction
                     JOIN agenturm_history_batches correction_batch
                       ON correction_batch.request_id = correction.request_id
                     WHERE correction.source_id = o.source_id
                       AND correction.event_id = o.event_id
                       AND correction.revision > o.revision
                       AND correction_batch.sequence <= ?
                   )
                   AND NOT EXISTS (
                     SELECT 1 FROM agenturm_retired_observations retired
                     WHERE retired.source_id = o.source_id
                       AND retired.event_id = o.event_id
                       AND retired.revision > o.revision
                   )
                 ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
                 LIMIT {limit_plus_one}
               ) AS w
             )"
        ));
        selects.push_str(&format!(
            "SELECT {index} AS branch, event_id, revision, scope, worker_id, turn_id,
                    operation_id, observed_at_unix_ns,
                    CASE WHEN relevant THEN kind_json ELSE NULL END AS kind_json,
                    rank, page_count, relevant, worker_count
             FROM (
               SELECT b.event_id, b.revision, b.scope, b.worker_id, b.turn_id,
                      b.operation_id, b.observed_at_unix_ns, b.kind_json, b.rank,
                      b.page_count, b.worker_count,
                      CASE WHEN json_extract(b.kind_json, '$.kind') IN {DECISION_KINDS_SQL}
                           THEN 1 ELSE 0 END AS relevant
               FROM b{index} AS b
             )
             WHERE relevant = 1 AND rank <= {limit}
                OR rank = page_count
                OR rank = {limit}"
        ));
    }
    format!("WITH {ctes}\n{selects}")
}

fn map_compact_admission_error(error: crate::v2_admission::AdmissionError) -> StoreError {
    match error {
        crate::v2_admission::AdmissionError::Invalid(message) => StoreError::Invalid(message),
        crate::v2_admission::AdmissionError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        } => StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id,
        },
        crate::v2_admission::AdmissionError::SnapshotReplaced => StoreError::SnapshotReplaced,
        crate::v2_admission::AdmissionError::Sqlite(error) => StoreError::Sqlite(error),
        crate::v2_admission::AdmissionError::Serialization(error) => {
            StoreError::Serialization(error)
        }
        crate::v2_admission::AdmissionError::CorruptState(message) => StoreError::Invalid(message),
        _ => StoreError::Invalid("compact history read failed"),
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_observation(
    key: &SessionKey,
    event_id: String,
    revision: i64,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: String,
) -> Result<Observation> {
    let harness_id = ExtensionId::parse(key.harness_id.clone())
        .map_err(|_| StoreError::Invalid("harness ID"))?;
    let revision = u32::try_from(revision)
        .map_err(|_| StoreError::Invalid("observation revision is invalid"))?;
    let observed_at_unix_ns = u64::try_from(observed_at_unix_ns)
        .map_err(|_| StoreError::Invalid("observation timestamp is invalid"))?;
    let scope = match scope.as_str() {
        "session" => ObservationScope::Session,
        "source" => ObservationScope::Source,
        _ => return Err(StoreError::Invalid("stored observation scope is invalid")),
    };
    let kind: ObservationKind = serde_json::from_str(&kind_json)?;
    Ok(Observation {
        harness_id,
        event_id,
        revision,
        identity: ObservationIdentity {
            scope,
            session_id: Some(key.session_id.clone()),
            worker_id,
            turn_id,
            operation_id,
        },
        observed_at_unix_ns,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CompactStore, ObservationBatch, ObservationIdentity as StoredIdentity, StoredObservation,
        StoredScope,
    };
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "agenturm-decision-summary-{name}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn db(&self) -> PathBuf {
            self.0.join("history.sqlite")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn lifecycle_event(
        _source: &str,
        session: &str,
        event: &str,
        state: &str,
        at: u64,
    ) -> StoredObservation {
        StoredObservation {
            event_id: event.into(),
            revision: 0,
            observed_at_unix_ns: at,
            identity: StoredIdentity {
                scope: StoredScope::Session,
                session_id: Some(session.into()),
                worker_id: None,
                turn_id: Some("turn".into()),
                operation_id: None,
            },
            kind: crate::ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: None,
            },
        }
    }

    fn compact_batch(
        source: &str,
        previous: Option<&str>,
        next: &str,
        events: Vec<StoredObservation>,
    ) -> ObservationBatch {
        ObservationBatch::new_deterministic(source, previous.map(str::to_owned), next, events)
            .unwrap()
    }

    #[test]
    fn compact_summary_query_returns_recorded_lifecycle_facts() {
        let fixture = Fixture::new("compact");
        let path = fixture.db();
        let source = "harness.fixture-compact-summary";
        {
            let mut store = CompactStore::create_fresh(&path).unwrap();
            let batch = compact_batch(
                source,
                None,
                "seed",
                vec![lifecycle_event(
                    source,
                    "session-compact",
                    "run-compact",
                    "running",
                    10,
                )],
            );
            store.admit_batch(&batch).unwrap();
            store
                .diagnostic_connection()
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        let store = Store::open_read_only(&path).unwrap();
        let page = store
            .query_decision_summary(&DecisionSummaryQuery {
                sessions: vec![SessionKey {
                    harness_id: source.into(),
                    session_id: "session-compact".into(),
                }],
                snapshot_id: None,
                lifecycle_limit: 8,
            })
            .unwrap()
            .expect("compact summary query supported");
        assert_eq!(page.sessions.len(), 1);
        assert_eq!(page.sessions[0].lifecycles.len(), 1);
        assert_eq!(page.sessions[0].lifecycles[0].event_id, "run-compact");
        assert!(matches!(
            page.sessions[0].lifecycles[0].kind,
            ObservationKind::Lifecycle { ref state, .. } if state == "running"
        ));
        assert!(!page.sessions[0].lifecycles_truncated);
        let window = store
            .query_decision_observation_window(&DecisionWindowQuery {
                sessions: vec![SessionKey {
                    harness_id: source.into(),
                    session_id: "session-compact".into(),
                }],
                snapshot_id: None,
                limit: 500,
            })
            .unwrap()
            .expect("compact window query supported");
        assert_eq!(window.sessions.len(), 1);
        assert_eq!(window.sessions[0].loaded, 1);
        assert!(!window.sessions[0].has_more);
        assert!(window.sessions[0].oldest_page.is_none());
        assert_eq!(window.sessions[0].observations.len(), 1);
    }
}
