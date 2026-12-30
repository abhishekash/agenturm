//! Source-scoped session summaries over the durable observation history.

pub(crate) mod backfill;
#[cfg(test)]
pub(crate) mod tests;

pub use backfill::SessionCatalogBackfill;

use crate::{
    MAX_SESSION_KEY_BYTES, MAX_SOURCE_ID_BYTES, ObservationKind, Result, ReviewVersion, Store,
    StoreError, retention, validate_identifier,
};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::{ExtensionId, RelationshipKind};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_SESSION_PAGE_SIZE: usize = 256;
/// Maximum number of explicit session identities accepted by a pinned read.
pub const MAX_PINNED_SESSION_KEYS: usize = 200;
pub(super) const SCHEMA_WITH_READINESS: i64 = 30;

pub(super) struct CachedSessionPage {
    limit: usize,
    used_catalog: bool,
    version: i64,
    read: SessionRead,
    page: SessionPage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionRead {
    Exact,
    Roster,
    Preview,
}

fn current_sql(before: bool) -> String {
    let cursor = if before {
        "AND (last_activity_unix_ns, source_id, session_id) < (?3, ?4, ?5)"
    } else {
        ""
    };
    format!(
        "SELECT source_id, session_id, last_activity_unix_ns, latest_sequence, observation_count
         FROM agenturm_session_summaries INDEXED BY agenturm_session_summaries_by_activity
         WHERE (?2 IS NULL OR source_id = ?2)
           AND (?7 IS NULL OR source_id IN (SELECT value FROM json_each(?7)))
           {cursor}
         ORDER BY last_activity_unix_ns DESC, source_id DESC, session_id DESC
         LIMIT ?6"
    )
}

const HISTORICAL_SQL: &str =
    "SELECT o.source_id, o.session_id, MAX(o.observed_at_unix_ns) AS latest,
            MAX(h.sequence), COUNT(*)
     FROM agenturm_observations AS o
     JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
     WHERE o.session_id IS NOT NULL AND h.sequence <= ?1
       AND (?2 IS NULL OR o.source_id = ?2)
       AND (?7 IS NULL OR o.source_id IN (SELECT value FROM json_each(?7)))
     GROUP BY o.session_id, o.source_id
     HAVING ?3 IS NULL OR (latest, o.source_id, o.session_id) < (?3, ?4, ?5)
     ORDER BY latest DESC, o.source_id DESC, o.session_id DESC
     LIMIT ?6";

// Drive both pinned reads from the bounded, deduplicated key list. The current
// path seeks the summary primary key; the historical path seeks the session index.
const CURRENT_PINNED_SQL: &str = "WITH pinned(source_id, session_id) AS (
         SELECT DISTINCT json_extract(value, '$.harness_id'),
                         json_extract(value, '$.session_id')
         FROM json_each(?1)
     )
     SELECT s.source_id, s.session_id, s.last_activity_unix_ns, s.latest_sequence,
            s.observation_count
     FROM pinned AS p
     CROSS JOIN agenturm_session_summaries AS s
       ON s.source_id = p.source_id AND s.session_id = p.session_id
     ORDER BY s.last_activity_unix_ns DESC, s.source_id DESC, s.session_id DESC
     LIMIT ?2";

const HISTORICAL_PINNED_SQL: &str = "WITH pinned(source_id, session_id) AS (
         SELECT DISTINCT json_extract(value, '$.harness_id'),
                         json_extract(value, '$.session_id')
         FROM json_each(?1)
     )
     SELECT o.source_id, o.session_id, MAX(o.observed_at_unix_ns) AS latest,
            MAX(h.sequence), COUNT(*)
     FROM pinned AS p
     CROSS JOIN agenturm_observations AS o INDEXED BY agenturm_observations_by_session
       ON o.session_id = p.session_id AND o.source_id = p.source_id
     CROSS JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
     WHERE h.sequence <= ?3
     GROUP BY o.session_id, o.source_id
     ORDER BY latest DESC, o.source_id DESC, o.session_id DESC
     LIMIT ?2";

// Latest lifecycle/relationship facts for one session. Parameters:
// ?1 session, ?2 source, ?3 receipt watermark, ?4 kind, ?5 gap
// sequence floor, ?6 top lifecycle turn, ?7 runner-up turn maximum
// sequence, ?8 top turn maximum sequence (see turn_maxima_sql).
macro_rules! fact_sql {
    ($index:literal) => {
        concat!(
            "SELECT o.kind_json, o.observed_at_unix_ns, o.worker_id, o.turn_id, h.sequence
             FROM agenturm_observations AS o ",
            $index,
            "
             CROSS JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
             WHERE o.session_id = ?1 AND o.source_id = ?2 AND h.sequence <= ?3
               AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
               AND json_extract(o.kind_json, '$.kind') = ?4
               AND (?4 <> 'lifecycle' OR o.worker_id IS NULL)
               AND (?4 <> 'lifecycle' OR ?5 IS NULL OR h.sequence>=?5)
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
               AND (o.turn_id IS NULL
                    OR (CASE WHEN o.turn_id = ?6 THEN ?7 ELSE ?8 END) IS NULL
                    OR h.sequence >= (CASE WHEN o.turn_id = ?6 THEN ?7 ELSE ?8 END))
             ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC
             LIMIT 2"
        )
    };
}

pub(super) const LATEST_FACT_SQL: &str = fact_sql!("INDEXED BY agenturm_session_facts_by_kind");
const LEGACY_FACT_SQL: &str = fact_sql!("");

/// All eligible main-agent lifecycle rows for one session, newest first.
/// The caller reduces these rows in Rust: per-turn maximum sequences
/// (for the newer-turn rule `fact_sql` still applies to relationship
/// facts via ?6/?7/?8) and the top-two lifecycle candidates. Fetching
/// the sparse lifecycle set once replaces a correlated newer-turn scan
/// per candidate, which cost seconds per roster page at scale.
macro_rules! lifecycle_rows_sql {
    ($index:literal) => {
        concat!(
            "SELECT o.kind_json, o.observed_at_unix_ns, o.worker_id, o.turn_id, h.sequence
             FROM agenturm_observations AS o ",
            $index,
            "
             CROSS JOIN agenturm_history_batches AS h ON h.request_id = o.request_id
             WHERE o.session_id = ?1 AND o.source_id = ?2 AND h.sequence <= ?3
               AND json_extract(o.kind_json, '$.kind') IN ('lifecycle', 'relationship')
               AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
               AND o.worker_id IS NULL
               AND (?4 IS NULL OR h.sequence >= ?4)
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
             ORDER BY o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC"
        )
    };
}

const LATEST_LIFECYCLE_ROWS_SQL: &str =
    lifecycle_rows_sql!("INDEXED BY agenturm_session_facts_by_kind");
const LEGACY_LIFECYCLE_ROWS_SQL: &str = lifecycle_rows_sql!("");
const WORKER_LIFECYCLES_SQL: &str = "SELECT o.kind_json, o.observed_at_unix_ns, o.worker_id, o.turn_id
     FROM agenturm_observations AS o
     JOIN agenturm_history_batches AS h ON h.request_id=o.request_id
     WHERE o.session_id=?1 AND o.source_id=?2 AND h.sequence<=?3
       AND o.worker_id IS NOT NULL
       AND json_extract(o.kind_json,'$.kind')='lifecycle'
       AND (?4 IS NULL OR h.sequence>=?4)
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_observations correction
         JOIN agenturm_history_batches correction_batch ON correction_batch.request_id=correction.request_id
         WHERE correction.source_id=o.source_id AND correction.event_id=o.event_id
           AND correction.revision>o.revision AND correction_batch.sequence<=?3
       )
       AND NOT EXISTS (
         SELECT 1 FROM agenturm_retired_observations retired
         WHERE retired.source_id=o.source_id AND retired.event_id=o.event_id
           AND retired.revision>o.revision
       )
     ORDER BY o.worker_id, o.turn_id, o.observed_at_unix_ns DESC, o.event_id DESC, o.revision DESC";
macro_rules! source_gap_sql {
    ($index:literal) => {
        concat!(
            "SELECT MAX(h.sequence)
     FROM agenturm_observations gap ",
            $index,
            "
     CROSS JOIN agenturm_history_batches h ON h.request_id=gap.request_id
     WHERE gap.source_id=?1 AND gap.scope='source'
       AND json_extract(gap.kind_json,'$.kind')='diagnostic'
       AND json_extract(gap.kind_json,'$.code')='possible_source_gap'
       AND h.sequence<=?2"
        )
    };
}
const SOURCE_GAP_SEQUENCE_SQL: &str = source_gap_sql!("INDEXED BY agenturm_source_gaps");
const LEGACY_SOURCE_GAP_SEQUENCE_SQL: &str =
    source_gap_sql!("INDEXED BY agenturm_observations_by_source_time");
// Older collectors may still own the writer lease. A covering-index probe
// bounds legacy reads without assuming that an unchecked source has no gaps.
const LEGACY_SOURCE_GAP_PROBE_SQL: &str = "SELECT NOT EXISTS (
    SELECT 1 FROM agenturm_observations INDEXED BY agenturm_observations_by_source_time
    WHERE source_id=?1 LIMIT 1 OFFSET ?2)";
const LEGACY_SOURCE_GAP_LIMIT: i64 = 256;

fn lifecycle_state(kind_json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(kind_json)
        .ok()?
        .get("state")?
        .as_str()
        .map(str::to_owned)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionQuery {
    pub harness_id: Option<String>,
    pub limit: usize,
    pub snapshot_id: Option<ReadSnapshot>,
    pub before: Option<SessionPosition>,
    /// Explicit source/session identities to include in a bounded pinned read.
    /// This cannot be combined with a pagination cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_keys: Option<Vec<SessionKey>>,
}

impl SessionQuery {
    pub fn latest(limit: usize) -> Self {
        Self {
            harness_id: None,
            limit,
            snapshot_id: None,
            before: None,
            session_keys: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionKey {
    pub harness_id: String,
    pub session_id: String,
}

/// An exclusive position ordered by last observed time, source, then session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPosition {
    pub observed_at_unix_ns: u64,
    pub harness_id: String,
    pub session_id: String,
    pub snapshot_id: ReadSnapshot,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPage {
    /// Newest first, with descending source and session IDs as tie-breakers.
    pub sessions: Vec<SessionSummary>,
    pub snapshot_id: ReadSnapshot,
    pub next_before: Option<SessionPosition>,
    /// Local readers could not verify lifecycle coverage on a legacy index.
    #[serde(skip)]
    pub lifecycle_coverage_partial: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    pub harness_id: ExtensionId,
    pub session_id: String,
    pub observed_at_unix_ns: u64,
    pub review_version: ReviewVersion,
    /// Most recent recorded lifecycle fact, regardless of when activity
    /// last arrived. The fact's worker and turn anchors remain explicit.
    pub lifecycle: Option<SessionLifecycle>,
    /// Latest independent lifecycle for each bounded worker/turn anchor.
    #[serde(default)]
    pub worker_lifecycles: Vec<SessionLifecycle>,
    /// True when more than the retained worker/turn limit was found.
    #[serde(default)]
    pub worker_lifecycles_truncated: bool,
    /// Most recent explicit relationship in the retained, pinned source.
    /// The parent is scoped to `harness_id` and may be outside this page.
    pub parent_session_id: Option<String>,
    pub relationship_kind: Option<RelationshipKind>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionLifecycle {
    pub observed_at_unix_ns: u64,
    pub state: String,
    pub reason_code: Option<String>,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
}

impl Store {
    /// A first-screen subset for readers that would otherwise have to group
    /// the entire observation history. Candidate discovery uses a fixed
    /// window of the time index. Pinned reads supply retained counts and the
    /// available lifecycle facts. Only the full roster owns a pagination cursor.
    pub fn recent_sessions_during_catalog_build(&self) -> Result<Option<SessionPage>> {
        let version: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version < 28
            || (version >= SCHEMA_WITH_READINESS && backfill::is_ready(&self.connection)?)
        {
            return Ok(None);
        }
        let mut stmt = self.connection.prepare_cached(
            "SELECT source_id, session_id FROM (
                 SELECT source_id, session_id, observed_at_unix_ns
                 FROM agenturm_observations INDEXED BY agenturm_observations_by_time
                 ORDER BY observed_at_unix_ns DESC, source_id DESC, event_id DESC, revision DESC
                 LIMIT 512
             ) WHERE session_id IS NOT NULL
             GROUP BY source_id, session_id
             ORDER BY MAX(observed_at_unix_ns) DESC, source_id DESC, session_id DESC LIMIT 16",
        )?;
        let keys = stmt
            .query_map([], |row| {
                Ok(SessionKey {
                    harness_id: row.get(0)?,
                    session_id: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if keys.is_empty() {
            return Ok(None);
        }
        let mut query = SessionQuery::latest(keys.len());
        query.session_keys = Some(keys);
        self.query_roster_sessions(&query).map(Some)
    }

    /// Reads at most the requested number of source-scoped sessions at a
    /// pinned observation watermark. Source-wide diagnostics are excluded.
    /// An active traversal keeps its ordering and lifecycle evidence when
    /// later collection commits. Pruning expires older snapshots.
    pub fn query_sessions(&self, query: &SessionQuery) -> Result<SessionPage> {
        self.query_sessions_impl(query, None, SessionRead::Exact)
    }

    /// Interactive roster reads bound diagnostic work on older stores. If
    /// coverage cannot be verified, the page omits the affected run states.
    pub fn query_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage> {
        self.query_sessions_impl(query, None, SessionRead::Roster)
    }

    /// First paint from the ready session catalog, before reading lifecycle
    /// facts. The returned identities and review versions share a snapshot.
    /// Legacy preview callers do not own pagination; the bounded decision
    /// summary preview uses [`Self::decision_roster_preview`] when it needs the
    /// continuation cursor.
    pub fn session_roster_preview(&self, limit: usize) -> Result<SessionPage> {
        let mut page = self.decision_roster_preview(limit)?;
        page.next_before = None;
        Ok(page)
    }

    /// Bounded indexed catalog preview with an optional continuation cursor
    /// for the decision Home summary page.
    pub fn decision_roster_preview(&self, limit: usize) -> Result<SessionPage> {
        self.query_sessions_impl(&SessionQuery::latest(limit), None, SessionRead::Preview)
    }

    pub fn query_sessions_from_sources(
        &self,
        query: &SessionQuery,
        allowed_sources: &BTreeSet<ExtensionId>,
    ) -> Result<SessionPage> {
        self.query_sessions_impl(query, Some(allowed_sources), SessionRead::Exact)
    }

    fn query_sessions_impl(
        &self,
        query: &SessionQuery,
        allowed_sources: Option<&BTreeSet<ExtensionId>>,
        read: SessionRead,
    ) -> Result<SessionPage> {
        if !(1..=MAX_SESSION_PAGE_SIZE).contains(&query.limit) {
            return Err(StoreError::Invalid("session page limit is invalid"));
        }
        if let Some(harness_id) = &query.harness_id {
            parse_harness_id(harness_id)?;
        }
        if let Some(keys) = &query.session_keys {
            if keys.is_empty()
                || keys.len() > MAX_PINNED_SESSION_KEYS
                || query.before.is_some()
                || query.limit < keys.len()
            {
                return Err(StoreError::Invalid("pinned session read is invalid"));
            }
            for key in keys {
                let source = parse_harness_id(&key.harness_id)?;
                validate_identifier(&key.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
                if query
                    .harness_id
                    .as_ref()
                    .is_some_and(|id| id != source.as_str())
                    || allowed_sources.is_some_and(|sources| !sources.contains(&source))
                {
                    return Err(StoreError::Invalid("pinned session source is not allowed"));
                }
            }
        }
        if let Some(before) = &query.before {
            parse_harness_id(&before.harness_id)?;
            validate_identifier(&before.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
            if before.observed_at_unix_ns > i64::MAX as u64 {
                return Err(StoreError::Invalid("session cursor timestamp is invalid"));
            }
            if query.snapshot_id != Some(before.snapshot_id) {
                return Err(StoreError::Invalid(
                    "session cursor snapshot does not match",
                ));
            }
            if query
                .harness_id
                .as_ref()
                .is_some_and(|id| *id != before.harness_id)
            {
                return Err(StoreError::Invalid("session cursor source does not match"));
            }
        }

        #[cfg(test)]
        tests::reset_work();
        let transaction = self.connection.unchecked_transaction()?;
        let (snapshot_id, receipt_watermark, current) =
            retention::resolve_read_snapshot_with_currentness(&transaction, query.snapshot_id)?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let used_catalog =
            current && version >= SCHEMA_WITH_READINESS && backfill::is_ready(&transaction)?;
        #[cfg(test)]
        let used_catalog = used_catalog && !tests::legacy_catalog();
        if read == SessionRead::Preview && !used_catalog {
            return Ok(SessionPage::default());
        }
        // Only reuse the unrestricted first page. Resolve its watermark and
        // retention incarnation in this transaction before consulting the cache.
        let cacheable = read != SessionRead::Preview
            && allowed_sources.is_none()
            && query.harness_id.is_none()
            && query.before.is_none()
            && query.snapshot_id.is_none()
            && query.session_keys.is_none();
        if cacheable
            && let Some(cached) = &*self.latest_session_page.borrow()
            && cached.limit == query.limit
            && cached.page.snapshot_id == snapshot_id
            && cached.used_catalog == used_catalog
            && cached.version == version
            && cached.read == read
        {
            return Ok(cached.page.clone());
        }
        let current_sql = (used_catalog && query.session_keys.is_none())
            .then(|| current_sql(query.before.is_some()));
        let sql = match (query.session_keys.is_some(), used_catalog) {
            (true, true) => CURRENT_PINNED_SQL,
            (true, false) => HISTORICAL_PINNED_SQL,
            (false, _) => current_sql.as_deref().unwrap_or(HISTORICAL_SQL),
        };
        let mut list = transaction.prepare_cached(sql)?;
        #[cfg(test)]
        tests::clear_status(&list);
        let map = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, u64>(2)?,
                ReviewVersion {
                    receipt_sequence: row.get(3)?,
                    retained_observations: row.get(4)?,
                    read_incarnation: snapshot_id.incarnation(),
                },
            ))
        };
        let limit = (query.limit + 1) as i64;
        let mut rows = if let Some(keys) = &query.session_keys {
            let keys = serde_json::to_string(keys)?;
            if used_catalog {
                list.query_map(params![keys, limit], map)?
            } else {
                list.query_map(params![keys, limit, receipt_watermark], map)?
            }
        } else {
            let before = query.before.as_ref();
            list.query_map(
                params![
                    receipt_watermark,
                    query.harness_id,
                    before.map(|position| position.observed_at_unix_ns as i64),
                    before.map(|position| position.harness_id.as_str()),
                    before.map(|position| position.session_id.as_str()),
                    limit,
                    allowed_sources.map(serde_json::to_string).transpose()?,
                ],
                map,
            )?
        };

        if read == SessionRead::Preview {
            let mut sessions: Vec<SessionSummary> = Vec::new();
            for packed in rows.by_ref().take(query.limit) {
                let (harness_id, session_id, observed_at_unix_ns, review_version) = packed?;
                sessions.push(SessionSummary {
                    harness_id: parse_harness_id(&harness_id)?,
                    session_id,
                    observed_at_unix_ns,
                    review_version,
                    lifecycle: None,
                    worker_lifecycles: Vec::new(),
                    worker_lifecycles_truncated: false,
                    parent_session_id: None,
                    relationship_kind: None,
                });
            }
            let has_more = rows.next().transpose()?.is_some();
            let next_before = if has_more {
                sessions.last().map(|last| SessionPosition {
                    observed_at_unix_ns: last.observed_at_unix_ns,
                    harness_id: last.harness_id.as_str().to_owned(),
                    session_id: last.session_id.clone(),
                    snapshot_id,
                })
            } else {
                None
            };
            return Ok(SessionPage {
                sessions,
                snapshot_id,
                next_before,
                lifecycle_coverage_partial: false,
            });
        }

        // Load lifecycle and relationship facts only for these summaries.
        // Modern stores have a sparse index for these two fact kinds.
        let mut latest_fact = transaction.prepare_cached(if version >= 28 {
            LATEST_FACT_SQL
        } else {
            LEGACY_FACT_SQL
        })?;
        let mut worker_facts = (version >= 34)
            .then(|| transaction.prepare_cached(WORKER_LIFECYCLES_SQL))
            .transpose()?;
        let mut lifecycle_rows_stmt = transaction.prepare_cached(if version >= 28 {
            LATEST_LIFECYCLE_ROWS_SQL
        } else {
            LEGACY_LIFECYCLE_ROWS_SQL
        })?;
        let mut legacy_gap_probe = (read == SessionRead::Roster && (28..35).contains(&version))
            .then(|| transaction.prepare_cached(LEGACY_SOURCE_GAP_PROBE_SQL))
            .transpose()?;
        let mut source_gap = transaction.prepare_cached(match version {
            35.. => SOURCE_GAP_SEQUENCE_SQL,
            28.. => LEGACY_SOURCE_GAP_SEQUENCE_SQL,
            _ => source_gap_sql!(""),
        })?;
        #[cfg(test)]
        tests::clear_status(&latest_fact);
        let mut sessions = Vec::<SessionSummary>::with_capacity(query.limit);
        let mut source_gaps = BTreeMap::<String, (bool, Option<u64>)>::new();
        let mut lifecycle_coverage_partial = false;
        for packed in rows.by_ref().take(query.limit) {
            let (harness_id, session_id, observed_at_unix_ns, review_version) = packed?;
            let (coverage_known, gap_sequence) =
                if let Some(coverage) = source_gaps.get(&harness_id) {
                    *coverage
                } else {
                    let coverage_known = match &mut legacy_gap_probe {
                        Some(probe) => probe
                            .query_row(params![harness_id, LEGACY_SOURCE_GAP_LIMIT], |row| {
                                row.get::<_, bool>(0)
                            })?,
                        None => true,
                    };
                    let sequence = if coverage_known {
                        source_gap.query_row(params![harness_id, receipt_watermark], |row| {
                            row.get::<_, Option<u64>>(0)
                        })?
                    } else {
                        None
                    };
                    source_gaps.insert(harness_id.clone(), (coverage_known, sequence));
                    (coverage_known, sequence)
                };
            lifecycle_coverage_partial |= !coverage_known;
            // One sparse pass over this session's lifecycle rows serves
            // both jobs: per-turn maxima (top two turns, for the
            // newer-turn rule) and the lifecycle candidates themselves.
            let (top_turn, top_sequence, runner_sequence, lifecycle_candidates) = if coverage_known
            {
                let mut rows = lifecycle_rows_stmt.query(params![
                    session_id,
                    harness_id,
                    receipt_watermark,
                    gap_sequence
                ])?;
                let mut all = Vec::new();
                while let Some(row) = rows.next()? {
                    all.push((
                        row.get::<_, String>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ));
                }
                drop(rows);
                let mut top: Option<(String, i64)> = None;
                let mut runner: Option<i64> = None;
                for (_, _, _, turn_id, sequence) in &all {
                    let Some(turn) = turn_id else { continue };
                    match &top {
                        None => top = Some((turn.clone(), *sequence)),
                        Some((_, top_sequence)) if *sequence > *top_sequence => {
                            runner = Some(*top_sequence);
                            top = Some((turn.clone(), *sequence));
                        }
                        Some(_) => {
                            if runner.is_none_or(|current| *sequence > current) {
                                runner = Some(*sequence);
                            }
                        }
                    }
                }
                let top_turn_name = top.as_ref().map(|(turn, _)| turn.clone());
                let top_sequence = top.as_ref().map(|(_, sequence)| *sequence);
                let candidates = all
                    .into_iter()
                    .filter(|(_, _, _, turn_id, sequence)| {
                        let Some(turn) = turn_id else {
                            return true;
                        };
                        let floor = if Some(turn.as_str()) == top_turn_name.as_deref() {
                            runner
                        } else {
                            top_sequence
                        };
                        floor.is_none_or(|floor| *sequence >= floor)
                    })
                    .take(2)
                    .collect::<Vec<_>>();
                (top_turn_name, top_sequence, runner, candidates)
            } else {
                (None, None, None, Vec::new())
            };
            let lifecycle = lifecycle_candidates
                .first()
                .filter(|first| {
                    !lifecycle_candidates.get(1).is_some_and(|second| {
                        first.1 == second.1 && first.4 == second.4 && lifecycle_state(&first.0) != lifecycle_state(&second.0)
                    })
                })
                .map(
                    |(kind, observed_at_unix_ns, worker_id, turn_id, _sequence)| -> Result<SessionLifecycle> {
                        let ObservationKind::Lifecycle { state, reason_code } =
                            serde_json::from_str(kind)?
                        else {
                            return Err(StoreError::Invalid("invalid stored session lifecycle"));
                        };
                        Ok(SessionLifecycle {
                            observed_at_unix_ns: *observed_at_unix_ns,
                            state,
                            reason_code,
                            worker_id: worker_id.clone(),
                            turn_id: turn_id.clone(),
                        })
                    },
                )
                .transpose()?;
            let relationship = if coverage_known {
                latest_fact
                    .query_row(
                        params![
                            session_id,
                            harness_id,
                            receipt_watermark,
                            "relationship",
                            gap_sequence,
                            top_turn.as_deref(),
                            runner_sequence,
                            top_sequence
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
            } else {
                None
            };
            let mut worker_lifecycles = Vec::new();
            let mut worker_lifecycles_truncated = false;
            if coverage_known && let Some(worker_facts) = worker_facts.as_mut() {
                let mut worker_rows = worker_facts.query(params![
                    session_id,
                    harness_id,
                    receipt_watermark,
                    gap_sequence
                ])?;
                let mut seen_workers = BTreeSet::new();
                while let Some(row) = worker_rows.next()? {
                    let kind_json: String = row.get(0)?;
                    let observed_at_unix_ns: u64 = row.get(1)?;
                    let worker_id: Option<String> = row.get(2)?;
                    let turn_id: Option<String> = row.get(3)?;
                    let (Some(worker_id), anchor) = (worker_id, turn_id.clone()) else {
                        continue;
                    };
                    if !seen_workers.insert((worker_id.clone(), anchor)) {
                        continue;
                    }
                    if worker_lifecycles.len() == 64 {
                        worker_lifecycles_truncated = true;
                        break;
                    }
                    let ObservationKind::Lifecycle { state, reason_code } =
                        serde_json::from_str(&kind_json)?
                    else {
                        return Err(StoreError::Invalid("invalid stored worker lifecycle"));
                    };
                    worker_lifecycles.push(SessionLifecycle {
                        observed_at_unix_ns,
                        state,
                        reason_code,
                        worker_id: Some(worker_id),
                        turn_id,
                    });
                }
            }
            let (parent_session_id, relationship_kind) = if let Some(kind) = relationship {
                let ObservationKind::Relationship {
                    relationship_kind,
                    parent_session_id,
                } = serde_json::from_str(&kind)?
                else {
                    return Err(StoreError::Invalid("invalid stored session relationship"));
                };
                (Some(parent_session_id), Some(relationship_kind))
            } else {
                (None, None)
            };
            sessions.push(SessionSummary {
                harness_id: parse_harness_id(&harness_id)?,
                session_id,
                observed_at_unix_ns,
                review_version,
                lifecycle,
                worker_lifecycles,
                worker_lifecycles_truncated,
                parent_session_id,
                relationship_kind,
            });
        }
        let next_before = if rows.next().transpose()?.is_some() {
            sessions.last().map(|last| SessionPosition {
                observed_at_unix_ns: last.observed_at_unix_ns,
                harness_id: last.harness_id.as_str().to_owned(),
                session_id: last.session_id.clone(),
                snapshot_id,
            })
        } else {
            None
        };
        #[cfg(test)]
        {
            drop(rows);
            tests::record_work(used_catalog, &list, &latest_fact);
        }
        let page = SessionPage {
            sessions,
            snapshot_id,
            next_before,
            lifecycle_coverage_partial,
        };
        if cacheable {
            self.latest_session_page.replace(Some(CachedSessionPage {
                limit: query.limit,
                used_catalog,
                version,
                read,
                page: page.clone(),
            }));
        }
        Ok(page)
    }
}

fn parse_harness_id(value: &str) -> Result<ExtensionId> {
    validate_identifier(value, MAX_SOURCE_ID_BYTES, "harness ID")?;
    ExtensionId::parse(value).map_err(|_| StoreError::Invalid("harness ID"))
}
