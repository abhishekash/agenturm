//! Compact roster and lifecycle readers for the opt-in Storage V2 candidate.
//!
//! # Candidate-only status and integration obligations
//!
//! This module is a crate-private candidate implementation. It is not wired
//! into `Store::open`, schema-36 candidate validation or production roster
//! dispatch in this change, and it never enables V2 automatically. The
//! orchestrator must register the module as `pub(crate) mod v2_roster;` and
//! dispatch the V1 session catalog methods
//! (`query_sessions`, `query_sessions_from_sources`, `query_roster_sessions`
//! and `session_roster_preview`) to the crate-private functions below after
//! explicit candidate activation. `recent_sessions_during_catalog_build`
//! returns `None` because the compact candidate has no legacy catalog build
//! state; its session summaries are maintained transactionally by C05.
//!
//! Every function accepts the same `SessionQuery`, cursor, source restriction
//! and snapshot contract as the matching V1 `Store` method. Reads run in one
//! SQLite read fence: the compact snapshot is resolved first, source
//! authorization is applied before rows are read or pages are limited, current
//! pages use `agenturm_session_summaries` through its activity index, pinned
//! historical pages aggregate compact observation rows at the snapshot
//! watermark, and only the bounded page reverse-maps dictionary identities,
//! decodes C04 kind/state codes and reads sparse lifecycle/relationship/worker
//! facts through the C06 compact indexes. Historical scans fail closed above
//! [`HISTORICAL_SCAN_BUDGET`] examined compact rows; pinned historical scans
//! account only for their indexed session-key ranges.
//!
//! # Projection helpers
//!
//! [`recompute_session_summaries`] recalculates only explicitly affected
//! `(source, session)` keys after retention removes observation rows. C05
//! admission already updates inserted retained keys transactionally; the
//! orchestrator wires this helper into the compact retention removal path.

#![allow(dead_code)]

use super::session_catalog::{MAX_PINNED_SESSION_KEYS, MAX_SESSION_PAGE_SIZE};
use super::v2_admission::{self, AdmissionError};
use super::v2_identity::{self, IdentityError};
use super::v2_indexes;
use super::v2_kind;
use super::{
    MAX_SESSION_KEY_BYTES, MAX_SOURCE_ID_BYTES, Result, ReviewVersion, SessionKey,
    SessionLifecycle, SessionPage, SessionPosition, SessionQuery, SessionSummary, StoreError,
    validate_identifier,
};
use agenturm_kernel::{ExtensionId, ObservationKind as KernelObservationKind, RelationshipKind};
use rusqlite::{Connection, OptionalExtension, params};
#[cfg(test)]
use rusqlite::{params_from_iter, types::Value};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::fmt::Write as _;

#[cfg(test)]
pub(crate) mod roster_work {
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    #[derive(Clone, Copy, Debug)]
    pub(crate) enum QueryPoint {
        CurrentRows,
        HistoricalRows,
        GapFloor,
        MaxSequence,
        TopRows,
        Runner,
        Candidates,
        Worker,
        WorkerPresence,
        Relationship,
    }

    impl QueryPoint {
        const ALL: [Self; 10] = [
            Self::CurrentRows,
            Self::HistoricalRows,
            Self::GapFloor,
            Self::MaxSequence,
            Self::TopRows,
            Self::Runner,
            Self::Candidates,
            Self::Worker,
            Self::WorkerPresence,
            Self::Relationship,
        ];

        fn index(self) -> usize {
            Self::ALL
                .iter()
                .position(|point| std::mem::discriminant(point) == std::mem::discriminant(&self))
                .expect("roster query point")
        }

        fn label(self) -> &'static str {
            match self {
                Self::CurrentRows => "current_rows",
                Self::HistoricalRows => "historical_rows",
                Self::GapFloor => "gap_floor",
                Self::MaxSequence => "max_sequence",
                Self::TopRows => "top_rows",
                Self::Runner => "runner",
                Self::Candidates => "candidates",
                Self::Worker => "worker",
                Self::WorkerPresence => "worker_presence",
                Self::Relationship => "relationship",
            }
        }
    }

    #[derive(Clone, Debug, Default)]
    pub(crate) struct RosterWorkTrace {
        calls: [u64; QueryPoint::ALL.len()],
        nanos: [u64; QueryPoint::ALL.len()],
    }

    impl RosterWorkTrace {
        pub(crate) fn to_json(&self) -> serde_json::Value {
            let mut points = serde_json::Map::new();
            for point in QueryPoint::ALL {
                let index = point.index();
                points.insert(
                    point.label().to_owned(),
                    serde_json::json!({"calls": self.calls[index], "nanos": self.nanos[index]}),
                );
            }
            serde_json::json!({
                "points": points,
                "total_queries": self.calls.iter().sum::<u64>(),
                "total_query_nanos": self.nanos.iter().sum::<u64>(),
            })
        }
    }

    thread_local! {
        static ENABLED: Cell<bool> = const { Cell::new(false) };
        static BATCH_MAX_SEQUENCE: Cell<bool> = const { Cell::new(false) };
        static CACHE_RELATIONSHIP: Cell<bool> = const { Cell::new(false) };
        static PROBE_WORKER_PRESENCE: Cell<bool> = const { Cell::new(false) };
        static TRACE: RefCell<RosterWorkTrace> = RefCell::new(RosterWorkTrace::default());
    }

    pub(crate) struct TraceGuard;

    impl Drop for TraceGuard {
        fn drop(&mut self) {
            ENABLED.set(false);
        }
    }

    pub(crate) fn trace_guard() -> TraceGuard {
        TRACE.with(|trace| *trace.borrow_mut() = RosterWorkTrace::default());
        ENABLED.set(true);
        TraceGuard
    }

    pub(crate) struct BatchMaxSequenceGuard(bool);

    impl Drop for BatchMaxSequenceGuard {
        fn drop(&mut self) {
            BATCH_MAX_SEQUENCE.set(self.0);
        }
    }

    pub(crate) fn batch_max_sequence_guard() -> BatchMaxSequenceGuard {
        BatchMaxSequenceGuard(BATCH_MAX_SEQUENCE.replace(true))
    }

    pub(crate) fn batch_max_sequence_enabled() -> bool {
        BATCH_MAX_SEQUENCE.get()
    }

    pub(super) struct CacheRelationshipGuard(bool);

    impl Drop for CacheRelationshipGuard {
        fn drop(&mut self) {
            CACHE_RELATIONSHIP.set(self.0);
        }
    }

    pub(super) fn cache_relationship_guard() -> CacheRelationshipGuard {
        CacheRelationshipGuard(CACHE_RELATIONSHIP.replace(true))
    }

    pub(super) fn cache_relationship_enabled() -> bool {
        CACHE_RELATIONSHIP.get()
    }

    pub(super) struct ProbeWorkerPresenceGuard(bool);

    impl Drop for ProbeWorkerPresenceGuard {
        fn drop(&mut self) {
            PROBE_WORKER_PRESENCE.set(self.0);
        }
    }

    pub(super) fn probe_worker_presence_guard() -> ProbeWorkerPresenceGuard {
        ProbeWorkerPresenceGuard(PROBE_WORKER_PRESENCE.replace(true))
    }

    pub(super) fn probe_worker_presence_enabled() -> bool {
        PROBE_WORKER_PRESENCE.get()
    }

    pub(crate) fn snapshot() -> RosterWorkTrace {
        TRACE.with(|trace| trace.borrow().clone())
    }

    pub(crate) fn begin_query() -> Option<Instant> {
        ENABLED.get().then(Instant::now)
    }

    pub(crate) fn finish_query(point: QueryPoint, start: Option<Instant>) {
        let Some(start) = start else {
            return;
        };
        let nanos = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        let index = point.index();
        TRACE.with(|trace| {
            let mut trace = trace.borrow_mut();
            trace.calls[index] += 1;
            trace.nanos[index] += nanos;
        });
    }
}

/// Current-snapshot roster page through the summary activity index. Parameters:
/// harness_id, allowed_sources_json, before_time, before_source, before_session,
/// limit. The dictionary joins provide the compact keys needed by fact lookups
/// only for returned summary rows; a disjoint dictionary join is treated as a
/// corrupt stored identity, never silently guessed.
pub(crate) const CURRENT_SUMMARY_SQL: &str = "SELECT summary.source_id, summary.session_id,
            summary.last_activity_unix_ns, summary.latest_sequence,
            summary.observation_count, source.source_key, session.session_key
     FROM agenturm_session_summaries AS summary
     INDEXED BY agenturm_session_summaries_by_activity
     LEFT JOIN agenturm_v2_source_keys AS source
       ON source.source_id = CAST(summary.source_id AS BLOB)
     LEFT JOIN agenturm_v2_session_keys AS session
       ON session.source_key = source.source_key
      AND session.session_id = CAST(summary.session_id AS BLOB)
     WHERE (?1 IS NULL OR summary.source_id = ?1)
       AND (?2 IS NULL OR summary.source_id IN (SELECT value FROM json_each(?2)))
       AND (?3 IS NULL OR (summary.last_activity_unix_ns, summary.source_id, summary.session_id)
                           < (?3, ?4, ?5))
     ORDER BY summary.last_activity_unix_ns DESC, summary.source_id DESC,
              summary.session_id DESC
     LIMIT ?6";

/// Pinned current-snapshot read from the bounded, deduplicated key list.
pub(crate) const CURRENT_PINNED_SQL: &str = "WITH pinned(harness_id, session_id) AS (
         SELECT DISTINCT json_extract(value, '$.harness_id'),
                         json_extract(value, '$.session_id')
         FROM json_each(?1)
     )
     SELECT summary.source_id, summary.session_id,
            summary.last_activity_unix_ns, summary.latest_sequence,
            summary.observation_count, source.source_key, session.session_key
     FROM pinned AS pin
     CROSS JOIN agenturm_session_summaries AS summary
       ON summary.source_id = pin.harness_id
      AND summary.session_id = pin.session_id
     LEFT JOIN agenturm_v2_source_keys AS source
       ON source.source_id = CAST(summary.source_id AS BLOB)
     LEFT JOIN agenturm_v2_session_keys AS session
       ON session.source_key = source.source_key
      AND session.session_id = CAST(summary.session_id AS BLOB)
     ORDER BY summary.last_activity_unix_ns DESC, summary.source_id DESC,
              summary.session_id DESC
      LIMIT ?2";

/// Maximum compact observation rows examined by a historical roster read.
/// Current-summary reads are served by the activity index and do not use this
/// budget. Historical reads fail closed rather than scanning an unbounded
/// observation history.
pub(crate) const HISTORICAL_SCAN_BUDGET: usize = 4_096;

/// This bounded covering-index probe counts at most `budget + 1` rows. The
/// unpinned historical aggregate traverses this same index, so it only runs
/// after the probe proves the complete table is within budget.
pub(crate) const HISTORICAL_SCAN_PROBE_SQL: &str = "SELECT COUNT(*) FROM (
         SELECT 1 FROM agenturm_observations
         INDEXED BY agenturm_observations_by_session
         LIMIT ?1
     )";

/// Count at most `?3` rows in one indexed source/session range before running a
/// historical pinned aggregate over that same range.
pub(crate) const HISTORICAL_PINNED_SCAN_PROBE_SQL: &str = "SELECT COUNT(*) FROM (
         SELECT 1 FROM agenturm_observations AS observation
         INDEXED BY agenturm_observations_by_session
         WHERE observation.source_key = ?1 AND observation.session_key = ?2
         LIMIT ?3
     )";

/// Historical roster page at a pinned receipt watermark. Aggregate rows are
/// bounded by [`HISTORICAL_SCAN_BUDGET`] and ordered by external source/session
/// bytes from the C02 dictionaries; internal key allocation order is never
/// ordering.
pub(crate) const HISTORICAL_ROSTER_SQL: &str = "SELECT source.source_id,
            session.session_id, activity.latest_activity,
            activity.latest_sequence, activity.observation_count,
            activity.source_key, activity.session_key
     FROM (
         SELECT observation.source_key, observation.session_key,
                MAX(observation.observed_at_unix_ns) AS latest_activity,
                MAX(observation.history_sequence) AS latest_sequence,
                COUNT(*) AS observation_count
         FROM agenturm_observations AS observation
         INDEXED BY agenturm_observations_by_session
         WHERE observation.scope = 'session'
           AND observation.session_key IS NOT NULL
           AND observation.history_sequence <= ?1
           AND (?2 IS NULL OR observation.source_key = ?2)
           AND (?3 IS NULL OR observation.source_key IN (SELECT value FROM json_each(?3)))
         GROUP BY observation.source_key, observation.session_key
     ) AS activity
     JOIN agenturm_v2_source_keys AS source
       ON source.source_key = activity.source_key
     JOIN agenturm_v2_session_keys AS session
       ON session.session_key = activity.session_key
      AND session.source_key = activity.source_key
     WHERE (?4 IS NULL OR (activity.latest_activity, source.source_id, session.session_id)
                           < (?4, ?5, ?6))
     ORDER BY activity.latest_activity DESC, source.source_id DESC,
              session.session_id DESC
     LIMIT ?7";

const HISTORICAL_PINNED_AGG_SQL: &str =
    "SELECT MAX(observed_at_unix_ns), MAX(history_sequence), COUNT(*)
     FROM agenturm_observations AS observation
     INDEXED BY agenturm_observations_by_session
      WHERE observation.source_key = ?1 AND observation.session_key = ?2
        AND observation.history_sequence <= ?3";

// Sparse lifecycle facts use the C06 `agenturm_session_facts_by_kind` index.
// Superseded revisions and retired higher revisions are excluded exactly like
// the V1 catalog fact queries, and `?4` is the source gap sequence floor.
// Top-turn selection uses a max aggregate plus an index-ordered tie-break seek
// instead of sorting all per-session lifecycle rows.
const MAIN_LIFECYCLE_MAX_SEQUENCE_SQL: &str = "SELECT MAX(lifecycle.history_sequence)
     FROM agenturm_observations AS lifecycle
     INDEXED BY agenturm_session_facts_by_kind
     WHERE lifecycle.session_key = ?1 AND lifecycle.source_key = ?2
       AND lifecycle.kind_code IN (9, 19) AND lifecycle.kind_code = 9
       AND lifecycle.worker_id IS NULL
       AND lifecycle.history_sequence <= ?3 AND lifecycle.history_sequence >= ?4
       AND lifecycle.turn_id IS NOT NULL
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_observations AS correction
           WHERE correction.source_key = lifecycle.source_key
             AND correction.event_id = lifecycle.event_id
             AND correction.revision > lifecycle.revision
             AND correction.history_sequence <= ?3)
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_retired_observations AS retired
           WHERE retired.source_id = ?5
             AND retired.event_id = lifecycle.event_id
             AND retired.revision > lifecycle.revision)";

const MAIN_LIFECYCLE_TOP_ROWS_SQL: &str = "SELECT lifecycle.turn_id, lifecycle.history_sequence
     FROM agenturm_observations AS lifecycle
     INDEXED BY agenturm_session_facts_by_kind
     WHERE lifecycle.session_key = ?1 AND lifecycle.source_key = ?2
       AND lifecycle.kind_code IN (9, 19) AND lifecycle.kind_code = 9
       AND lifecycle.worker_id IS NULL
       AND lifecycle.history_sequence <= ?3 AND lifecycle.history_sequence >= ?4
       AND lifecycle.turn_id IS NOT NULL AND lifecycle.history_sequence = ?6
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_observations AS correction
           WHERE correction.source_key = lifecycle.source_key
             AND correction.event_id = lifecycle.event_id
             AND correction.revision > lifecycle.revision
             AND correction.history_sequence <= ?3)
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_retired_observations AS retired
           WHERE retired.source_id = ?5
             AND retired.event_id = lifecycle.event_id
             AND retired.revision > lifecycle.revision)
     ORDER BY lifecycle.observed_at_unix_ns DESC, lifecycle.event_id DESC,
              lifecycle.revision DESC
     LIMIT 2";

const MAIN_LIFECYCLE_RUNNER_SQL: &str = "SELECT MAX(lifecycle.history_sequence)
     FROM agenturm_observations AS lifecycle
     INDEXED BY agenturm_session_facts_by_kind
     WHERE lifecycle.session_key = ?1 AND lifecycle.source_key = ?2
       AND lifecycle.kind_code IN (9, 19) AND lifecycle.kind_code = 9
       AND lifecycle.worker_id IS NULL
       AND lifecycle.history_sequence <= ?3 AND lifecycle.history_sequence >= ?4
       AND lifecycle.turn_id IS NOT NULL AND lifecycle.history_sequence < ?6
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_observations AS correction
           WHERE correction.source_key = lifecycle.source_key
             AND correction.event_id = lifecycle.event_id
             AND correction.revision > lifecycle.revision
             AND correction.history_sequence <= ?3)
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_retired_observations AS retired
           WHERE retired.source_id = ?5
             AND retired.event_id = lifecycle.event_id
             AND retired.revision > lifecycle.revision)";

const MAIN_LIFECYCLE_CANDIDATES_SQL: &str =
    "SELECT lifecycle.kind_json, lifecycle.kind_code, lifecycle.state_code,
            lifecycle.observed_at_unix_ns, lifecycle.worker_id,
            lifecycle.turn_id, lifecycle.event_id, lifecycle.revision,
            lifecycle.history_sequence
     FROM agenturm_observations AS lifecycle
     INDEXED BY agenturm_session_facts_by_kind
     WHERE lifecycle.session_key = ?1 AND lifecycle.source_key = ?2
       AND lifecycle.kind_code IN (9, 19) AND lifecycle.kind_code = 9
       AND lifecycle.worker_id IS NULL
       AND lifecycle.history_sequence <= ?3 AND lifecycle.history_sequence >= ?4
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_observations AS correction
           WHERE correction.source_key = lifecycle.source_key
             AND correction.event_id = lifecycle.event_id
             AND correction.revision > lifecycle.revision
             AND correction.history_sequence <= ?3)
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_retired_observations AS retired
           WHERE retired.source_id = ?5
             AND retired.event_id = lifecycle.event_id
             AND retired.revision > lifecycle.revision)
       AND (lifecycle.turn_id IS NULL
            OR ?6 IS NULL
            OR (lifecycle.turn_id = ?6
                AND (?7 IS NULL OR lifecycle.history_sequence >= ?7))
            OR (lifecycle.turn_id <> ?6
                AND (?8 IS NULL OR lifecycle.history_sequence >= ?8)))
     ORDER BY lifecycle.observed_at_unix_ns DESC, lifecycle.event_id DESC,
              lifecycle.revision DESC
     LIMIT 2";

const RELATIONSHIP_SQL: &str = "SELECT relationship.kind_json, relationship.kind_code,
            relationship.state_code
     FROM agenturm_observations AS relationship
     INDEXED BY agenturm_session_facts_by_kind
      WHERE relationship.session_key = ?1 AND relationship.source_key = ?2
        AND relationship.kind_code IN (9, 19) AND relationship.kind_code = 19
        AND relationship.history_sequence <= ?3
       AND NOT EXISTS (
           SELECT 1 FROM agenturm_observations AS correction
           WHERE correction.source_key = relationship.source_key
             AND correction.event_id = relationship.event_id
             AND correction.revision > relationship.revision
             AND correction.history_sequence <= ?3)
        AND NOT EXISTS (
            SELECT 1 FROM agenturm_retired_observations AS retired
            WHERE retired.source_id = ?4
             AND retired.event_id = relationship.event_id
             AND retired.revision > relationship.revision)
        AND (relationship.turn_id IS NULL
             OR (CASE WHEN relationship.turn_id = ?5 THEN ?6 ELSE ?7 END) IS NULL
             OR relationship.history_sequence >=
                (CASE WHEN relationship.turn_id = ?5 THEN ?6 ELSE ?7 END))
     ORDER BY relationship.observed_at_unix_ns DESC,
              relationship.event_id DESC, relationship.revision DESC
     LIMIT 1";

const WORKER_LIFECYCLE_SQL: &str = "WITH ranked AS (
         SELECT lifecycle.kind_json, lifecycle.kind_code, lifecycle.state_code,
                lifecycle.observed_at_unix_ns, lifecycle.event_id,
                lifecycle.revision, lifecycle.worker_id, lifecycle.turn_id,
                ROW_NUMBER() OVER (
                    PARTITION BY lifecycle.worker_id, lifecycle.turn_id
                    ORDER BY lifecycle.observed_at_unix_ns DESC,
                             lifecycle.event_id DESC, lifecycle.revision DESC
                ) AS anchor_rank
          FROM agenturm_observations AS lifecycle
         INDEXED BY agenturm_worker_lifecycles_by_session
          WHERE lifecycle.session_key = ?1 AND lifecycle.source_key = ?2
            AND lifecycle.worker_id IS NOT NULL AND lifecycle.turn_id IS NOT NULL
            AND lifecycle.kind_code = 9
           AND lifecycle.history_sequence <= ?3 AND lifecycle.history_sequence >= ?4
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations AS correction
               WHERE correction.source_key = lifecycle.source_key
                 AND correction.event_id = lifecycle.event_id
                 AND correction.revision > lifecycle.revision
                 AND correction.history_sequence <= ?3)
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_retired_observations AS retired
               WHERE retired.source_id = ?5
                 AND retired.event_id = lifecycle.event_id
                 AND retired.revision > lifecycle.revision)
     )
     SELECT kind_json, kind_code, state_code, observed_at_unix_ns,
            worker_id, turn_id
     FROM ranked WHERE anchor_rank = 1
     ORDER BY worker_id ASC, turn_id ASC
     LIMIT 65";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RosterRead {
    Exact,
    Roster,
    Preview,
}

#[derive(Default)]
struct GapCache {
    gaps: BTreeMap<i64, i64>,
}

struct SessionFacts {
    lifecycle: Option<SessionLifecycle>,
    worker_lifecycles: Vec<SessionLifecycle>,
    worker_lifecycles_truncated: bool,
    parent_session_id: Option<String>,
    relationship_kind: Option<RelationshipKind>,
}

struct RawLifecycle {
    lifecycle: SessionLifecycle,
    history_sequence: i64,
}

struct CurrentSummaryRow {
    source_id: String,
    session_id: String,
    observed_at: i64,
    latest_sequence: i64,
    observation_count: i64,
    source_key: Option<i64>,
    session_key: Option<i64>,
}

struct HistoricalSummaryRow {
    source_id: String,
    session_id: String,
    observed_at: i64,
    latest_sequence: i64,
    observation_count: i64,
    source_key: i64,
    session_key: i64,
}

pub(crate) fn recent_sessions_during_catalog_build(
    _connection: &Connection,
) -> Result<Option<SessionPage>> {
    Ok(None)
}

pub(crate) fn query_sessions(connection: &Connection, query: &SessionQuery) -> Result<SessionPage> {
    query_sessions_impl(connection, query, None, RosterRead::Exact)
}

#[cfg(test)]
pub(crate) fn query_sessions_batched_max_sequence_for_test(
    connection: &Connection,
    query: &SessionQuery,
) -> Result<SessionPage> {
    if query.snapshot_id.is_some() || query.before.is_some() || query.session_keys.is_some() {
        return Err(StoreError::Invalid(
            "batched max-sequence test query requires an unpinned current page",
        ));
    }
    let _guard = roster_work::batch_max_sequence_guard();
    query_sessions_impl(connection, query, None, RosterRead::Exact)
}

/// C10 diagnostic only: leave the relationship query unchanged, but isolate
/// the cost of preparing it per row by reusing the connection's statement.
#[cfg(test)]
pub(crate) fn query_sessions_batched_with_cached_relationship_for_test(
    connection: &Connection,
    query: &SessionQuery,
) -> Result<SessionPage> {
    let _guard = roster_work::cache_relationship_guard();
    query_sessions_batched_max_sequence_for_test(connection, query)
}

/// Current-page C10 diagnostic only. Probe raw worker presence inside the
/// same read fence; run the unchanged worker query for every possible hit.
#[cfg(test)]
pub(crate) fn query_sessions_with_worker_presence_for_test(
    connection: &Connection,
    query: &SessionQuery,
) -> Result<SessionPage> {
    let _guard = roster_work::probe_worker_presence_guard();
    query_sessions_batched_with_cached_relationship_for_test(connection, query)
}

pub(crate) fn query_sessions_from_sources(
    connection: &Connection,
    query: &SessionQuery,
    allowed_sources: &BTreeSet<ExtensionId>,
) -> Result<SessionPage> {
    query_sessions_impl(connection, query, Some(allowed_sources), RosterRead::Exact)
}

pub(crate) fn query_roster_sessions(
    connection: &Connection,
    query: &SessionQuery,
) -> Result<SessionPage> {
    query_sessions_impl(connection, query, None, RosterRead::Roster)
}

pub(crate) fn session_roster_preview(connection: &Connection, limit: usize) -> Result<SessionPage> {
    let query = SessionQuery::latest(limit);
    query_sessions_impl(connection, &query, None, RosterRead::Preview)
}

fn validate_session_query(
    query: &SessionQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<()> {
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
            .is_some_and(|id| id != &before.harness_id)
        {
            return Err(StoreError::Invalid("session cursor source does not match"));
        }
    }
    Ok(())
}

fn query_sessions_impl(
    connection: &Connection,
    query: &SessionQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    read: RosterRead,
) -> Result<SessionPage> {
    validate_session_query(query, allowed_sources)?;
    with_read_fence(connection, |connection| {
        let (snapshot_id, watermark) =
            v2_admission::resolve_compact_snapshot(connection, query.snapshot_id)
                .map_err(map_admission_error)?;
        let at_head = if query.snapshot_id.is_none() {
            true
        } else {
            let (current, _) = v2_admission::resolve_compact_snapshot(connection, None)
                .map_err(map_admission_error)?;
            current == snapshot_id
        };
        let preview = read == RosterRead::Preview;
        let read_limit = if preview {
            query.limit
        } else {
            query
                .limit
                .checked_add(1)
                .ok_or(StoreError::Invalid("session page limit is invalid"))?
        };
        let mut sessions = Vec::new();
        let mut next_before = None;
        let mut gaps = GapCache::default();
        if at_head {
            #[cfg(test)]
            let trace_current = roster_work::begin_query();
            let rows = query_current_rows(connection, query, allowed_sources, read_limit)?;
            #[cfg(test)]
            roster_work::finish_query(roster_work::QueryPoint::CurrentRows, trace_current);
            #[cfg(test)]
            let batch_max_sequences = if roster_work::batch_max_sequence_enabled() && !preview {
                let fact_rows = rows.iter().take(query.limit).collect::<Vec<_>>();
                Some(batch_main_lifecycle_max_sequences(
                    connection, &fact_rows, watermark, &mut gaps,
                )?)
            } else {
                None
            };
            #[cfg(test)]
            let worker_presence = if roster_work::probe_worker_presence_enabled() && !preview {
                Some(probe_worker_presence(
                    connection,
                    &rows[..rows.len().min(query.limit)],
                )?)
            } else {
                None
            };
            let has_more = !preview && rows.len() > query.limit;
            for row in rows.into_iter().take(query.limit) {
                let source_id = parse_harness_id(&row.source_id)?;
                validate_identifier(&row.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
                let summary = if preview {
                    preview_summary(
                        source_id,
                        row.session_id,
                        row.observed_at,
                        row.latest_sequence,
                        row.observation_count,
                        snapshot_id,
                    )?
                } else {
                    let source_key = row
                        .source_key
                        .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
                    let session_key = row
                        .session_key
                        .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
                    #[cfg(test)]
                    let facts = load_facts(
                        connection,
                        FactKeys {
                            source_key,
                            session_key,
                            source_id: row.source_id.as_str(),
                        },
                        watermark,
                        &mut gaps,
                        batch_max_sequences.as_ref(),
                        worker_presence
                            .as_ref()
                            .is_none_or(|present| present.contains(&(source_key, session_key))),
                    )?;
                    #[cfg(not(test))]
                    let facts = load_facts(
                        connection,
                        FactKeys {
                            source_key,
                            session_key,
                            source_id: row.source_id.as_str(),
                        },
                        watermark,
                        &mut gaps,
                    )?;
                    build_summary(
                        source_id,
                        row.session_id,
                        row.observed_at,
                        row.latest_sequence,
                        row.observation_count,
                        snapshot_id,
                        facts,
                    )?
                };
                sessions.push(summary);
            }
            if has_more {
                next_before = sessions.last().map(|last| SessionPosition {
                    observed_at_unix_ns: last.observed_at_unix_ns,
                    harness_id: last.harness_id.as_str().to_owned(),
                    session_id: last.session_id.clone(),
                    snapshot_id,
                });
            }
        } else {
            #[cfg(test)]
            let trace_historical = roster_work::begin_query();
            let rows =
                query_historical_rows(connection, query, allowed_sources, watermark, read_limit)?;
            #[cfg(test)]
            roster_work::finish_query(roster_work::QueryPoint::HistoricalRows, trace_historical);
            let pinned = query.session_keys.is_some();
            let has_more = !pinned && !preview && rows.len() > query.limit;
            for row in rows.into_iter().take(query.limit) {
                let source_id = parse_harness_id(&row.source_id)?;
                validate_identifier(&row.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
                let summary = if preview {
                    preview_summary(
                        source_id,
                        row.session_id,
                        row.observed_at,
                        row.latest_sequence,
                        row.observation_count,
                        snapshot_id,
                    )?
                } else {
                    #[cfg(test)]
                    let facts = load_facts(
                        connection,
                        FactKeys {
                            source_key: row.source_key,
                            session_key: row.session_key,
                            source_id: row.source_id.as_str(),
                        },
                        watermark,
                        &mut gaps,
                        None,
                        true,
                    )?;
                    #[cfg(not(test))]
                    let facts = load_facts(
                        connection,
                        FactKeys {
                            source_key: row.source_key,
                            session_key: row.session_key,
                            source_id: row.source_id.as_str(),
                        },
                        watermark,
                        &mut gaps,
                    )?;
                    build_summary(
                        source_id,
                        row.session_id,
                        row.observed_at,
                        row.latest_sequence,
                        row.observation_count,
                        snapshot_id,
                        facts,
                    )?
                };
                sessions.push(summary);
            }
            if has_more {
                next_before = sessions.last().map(|last| SessionPosition {
                    observed_at_unix_ns: last.observed_at_unix_ns,
                    harness_id: last.harness_id.as_str().to_owned(),
                    session_id: last.session_id.clone(),
                    snapshot_id,
                });
            }
        }
        Ok(SessionPage {
            sessions,
            snapshot_id,
            next_before,
            lifecycle_coverage_partial: false,
        })
    })
}

fn preview_summary(
    harness_id: ExtensionId,
    session_id: String,
    observed_at: i64,
    latest_sequence: i64,
    observation_count: i64,
    snapshot_id: agenturm_kernel::ReadSnapshot,
) -> Result<SessionSummary> {
    let (observed_at_unix_ns, receipt_sequence, retained_observations) =
        normalize_summary_numbers(observed_at, latest_sequence, observation_count)?;
    Ok(SessionSummary {
        harness_id,
        session_id,
        observed_at_unix_ns,
        review_version: ReviewVersion {
            receipt_sequence,
            retained_observations,
            read_incarnation: snapshot_id.incarnation(),
        },
        lifecycle: None,
        worker_lifecycles: Vec::new(),
        worker_lifecycles_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
    })
}

fn build_summary(
    harness_id: ExtensionId,
    session_id: String,
    observed_at: i64,
    latest_sequence: i64,
    observation_count: i64,
    snapshot_id: agenturm_kernel::ReadSnapshot,
    facts: SessionFacts,
) -> Result<SessionSummary> {
    let (observed_at_unix_ns, receipt_sequence, retained_observations) =
        normalize_summary_numbers(observed_at, latest_sequence, observation_count)?;
    Ok(SessionSummary {
        harness_id,
        session_id,
        observed_at_unix_ns,
        review_version: ReviewVersion {
            receipt_sequence,
            retained_observations,
            read_incarnation: snapshot_id.incarnation(),
        },
        lifecycle: facts.lifecycle,
        worker_lifecycles: facts.worker_lifecycles,
        worker_lifecycles_truncated: facts.worker_lifecycles_truncated,
        parent_session_id: facts.parent_session_id,
        relationship_kind: facts.relationship_kind,
    })
}

fn normalize_summary_numbers(
    observed_at: i64,
    latest_sequence: i64,
    observation_count: i64,
) -> Result<(u64, u64, u64)> {
    let observed_at = u64::try_from(observed_at)
        .map_err(|_| StoreError::Invalid("stored session timestamp is invalid"))?;
    let latest_sequence = u64::try_from(latest_sequence)
        .map_err(|_| StoreError::Invalid("stored session sequence is invalid"))?;
    let observation_count = u64::try_from(observation_count)
        .map_err(|_| StoreError::Invalid("stored session count is invalid"))?;
    if observation_count == 0 {
        return Err(StoreError::Invalid("stored session count is invalid"));
    }
    Ok((observed_at, latest_sequence, observation_count))
}

fn query_current_rows(
    connection: &Connection,
    query: &SessionQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    limit: usize,
) -> Result<Vec<CurrentSummaryRow>> {
    let limit =
        i64::try_from(limit).map_err(|_| StoreError::Invalid("session page limit is invalid"))?;
    if let Some(keys) = &query.session_keys {
        let keys = serde_json::to_string(keys)?;
        let mut statement = connection.prepare_cached(CURRENT_PINNED_SQL)?;
        let rows = statement.query_map(params![keys, limit], current_row)?;
        return Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    if allowed_sources.is_some_and(|sources| sources.is_empty()) {
        return Ok(Vec::new());
    }
    if let (Some(harness_id), Some(allowed)) = (&query.harness_id, allowed_sources)
        && !allowed.iter().any(|source| source.as_str() == harness_id)
    {
        return Ok(Vec::new());
    }
    let allowed_json = allowed_sources.map(serde_json::to_string).transpose()?;
    let (before_time, before_source, before_session) = match query.before.as_ref() {
        Some(before) => (
            Some(
                i64::try_from(before.observed_at_unix_ns)
                    .map_err(|_| StoreError::Invalid("session cursor timestamp is invalid"))?,
            ),
            Some(before.harness_id.as_str()),
            Some(before.session_id.as_str()),
        ),
        None => (None, None, None),
    };
    let mut statement = connection.prepare_cached(CURRENT_SUMMARY_SQL)?;
    let rows = statement.query_map(
        params![
            query.harness_id.as_deref(),
            allowed_json,
            before_time,
            before_source,
            before_session,
            limit
        ],
        current_row,
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn current_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CurrentSummaryRow> {
    Ok(CurrentSummaryRow {
        source_id: row.get(0)?,
        session_id: row.get(1)?,
        observed_at: row.get(2)?,
        latest_sequence: row.get(3)?,
        observation_count: row.get(4)?,
        source_key: row.get(5)?,
        session_key: row.get(6)?,
    })
}

fn query_historical_rows(
    connection: &Connection,
    query: &SessionQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
    watermark: i64,
    limit: usize,
) -> Result<Vec<HistoricalSummaryRow>> {
    if let Some(keys) = &query.session_keys {
        return query_historical_pinned(connection, keys, watermark);
    }
    let limit =
        i64::try_from(limit).map_err(|_| StoreError::Invalid("session page limit is invalid"))?;
    let mut single_source_key = None;
    let mut allowed_keys_json = None;
    if let Some(harness_id) = &query.harness_id {
        if let Some(allowed) = allowed_sources
            && !allowed.iter().any(|source| source.as_str() == harness_id)
        {
            return Ok(Vec::new());
        }
        let Some((source_key, bytes)) = lookup_source_record(connection, harness_id)? else {
            return Ok(Vec::new());
        };
        decode_source_record(&bytes, Some(harness_id))?;
        single_source_key = Some(source_key);
    } else if let Some(allowed) = allowed_sources {
        if allowed.is_empty() {
            return Ok(Vec::new());
        }
        let mut keys = BTreeSet::new();
        for source_id in allowed {
            let Some((source_key, bytes)) = lookup_source_record(connection, source_id.as_str())?
            else {
                continue;
            };
            decode_source_record(&bytes, Some(source_id.as_str()))?;
            keys.insert(source_key);
        }
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        allowed_keys_json = Some(serde_json::to_string(
            &keys.into_iter().collect::<Vec<_>>(),
        )?);
    }
    ensure_unpinned_historical_scan_budget(connection)?;
    let (before_time, before_source, before_session) = match query.before.as_ref() {
        Some(before) => (
            Some(
                i64::try_from(before.observed_at_unix_ns)
                    .map_err(|_| StoreError::Invalid("session cursor timestamp is invalid"))?,
            ),
            Some(before.harness_id.as_bytes().to_vec()),
            Some(before.session_id.as_bytes().to_vec()),
        ),
        None => (None, None, None),
    };
    let mut statement = connection.prepare_cached(HISTORICAL_ROSTER_SQL)?;
    let rows = statement.query_map(
        params![
            watermark,
            single_source_key,
            allowed_keys_json,
            before_time,
            before_source.as_deref(),
            before_session.as_deref(),
            limit
        ],
        |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        },
    )?;
    let mut output = Vec::new();
    for row in rows {
        let (
            source_bytes,
            session_bytes,
            observed_at,
            latest_sequence,
            count,
            source_key,
            session_key,
        ) = row?;
        let source_id = decode_source_record(&source_bytes, None)?;
        let session_id = decode_session_bytes(&session_bytes)?;
        output.push(HistoricalSummaryRow {
            source_id,
            session_id,
            observed_at,
            latest_sequence,
            observation_count: count,
            source_key,
            session_key,
        });
    }
    Ok(output)
}

fn query_historical_pinned(
    connection: &Connection,
    keys: &[SessionKey],
    watermark: i64,
) -> Result<Vec<HistoricalSummaryRow>> {
    let mut unique = BTreeSet::new();
    for key in keys {
        unique.insert((key.harness_id.clone(), key.session_id.clone()));
    }
    let mut resolved = Vec::new();
    for (harness_id, session_id) in unique {
        let Some((source_key, source_bytes)) = lookup_source_record(connection, &harness_id)?
        else {
            continue;
        };
        let decoded_source = decode_source_record(&source_bytes, Some(harness_id.as_str()))?;
        debug_assert_eq!(decoded_source, harness_id);
        let Some((session_key, session_bytes)) =
            lookup_session_record(connection, source_key, &session_id)?
        else {
            continue;
        };
        let decoded_session = decode_session_bytes(&session_bytes)?;
        if decoded_session != session_id {
            return Err(StoreError::Invalid("stored session ID is invalid"));
        }
        resolved.push((harness_id, session_id, source_key, session_key));
    }

    // Each probe uses the same source/session index range as the aggregate and
    // reads at most the remaining budget plus one row. Prove the total work
    // bound before running any pinned aggregate.
    let mut remaining = HISTORICAL_SCAN_BUDGET;
    for (_, _, source_key, session_key) in &resolved {
        let probe_limit = remaining.checked_add(1).ok_or(StoreError::Invalid(
            "historical session scan budget is invalid",
        ))?;
        let examined = historical_scan_probe_count(
            connection,
            Some((*source_key, *session_key)),
            probe_limit,
        )?;
        if examined > remaining {
            return Err(StoreError::Invalid(
                "historical session scan budget exceeded",
            ));
        }
        remaining -= examined;
    }

    let mut rows = Vec::new();
    for (harness_id, session_id, source_key, session_key) in resolved {
        let (latest, sequence, count): (Option<i64>, Option<i64>, i64) = connection.query_row(
            HISTORICAL_PINNED_AGG_SQL,
            params![source_key, session_key, watermark],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if count == 0 {
            continue;
        }
        let latest = latest.ok_or(StoreError::Invalid("stored session timestamp is invalid"))?;
        let sequence = sequence.ok_or(StoreError::Invalid("stored session sequence is invalid"))?;
        rows.push(HistoricalSummaryRow {
            source_id: harness_id,
            session_id,
            observed_at: latest,
            latest_sequence: sequence,
            observation_count: count,
            source_key,
            session_key,
        });
    }
    rows.sort_by(|left, right| {
        right
            .observed_at
            .cmp(&left.observed_at)
            .then_with(|| right.source_id.as_bytes().cmp(left.source_id.as_bytes()))
            .then_with(|| right.session_id.as_bytes().cmp(left.session_id.as_bytes()))
    });
    Ok(rows)
}

fn ensure_unpinned_historical_scan_budget(connection: &Connection) -> Result<()> {
    let probe_limit = HISTORICAL_SCAN_BUDGET
        .checked_add(1)
        .ok_or(StoreError::Invalid(
            "historical session scan budget is invalid",
        ))?;
    let examined = historical_scan_probe_count(connection, None, probe_limit)?;
    if examined > HISTORICAL_SCAN_BUDGET {
        return Err(StoreError::Invalid(
            "historical session scan budget exceeded",
        ));
    }
    Ok(())
}

/// Return bounded index rows examined. The unpinned aggregate can traverse the
/// complete observation index; pinned probes seek one source/session range.
fn historical_scan_probe_count(
    connection: &Connection,
    source_session: Option<(i64, i64)>,
    limit: usize,
) -> Result<usize> {
    let limit = i64::try_from(limit)
        .map_err(|_| StoreError::Invalid("historical scan limit is invalid"))?;
    let count: i64 = if let Some((source_key, session_key)) = source_session {
        connection.query_row(
            HISTORICAL_PINNED_SCAN_PROBE_SQL,
            params![source_key, session_key, limit],
            |row| row.get(0),
        )?
    } else {
        connection.query_row(HISTORICAL_SCAN_PROBE_SQL, params![limit], |row| row.get(0))?
    };
    usize::try_from(count).map_err(|_| StoreError::Invalid("historical scan count is invalid"))
}

fn lookup_source_record(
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

fn lookup_session_record(
    connection: &Connection,
    source_key: i64,
    session_id: &str,
) -> Result<Option<(i64, Vec<u8>)>> {
    Ok(connection
        .query_row(
            "SELECT session_key, session_id FROM agenturm_v2_session_keys
             WHERE source_key = ?1 AND session_id = ?2",
            params![source_key, session_id.as_bytes()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?)
}

fn decode_source_record(bytes: &[u8], expected: Option<&str>) -> Result<String> {
    let value = std::str::from_utf8(bytes)
        .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?
        .to_owned();
    v2_identity::validate_source_id(&value)
        .map_err(|_| StoreError::Invalid("stored source ID is invalid"))?;
    if expected.is_some_and(|expected| expected != value) {
        return Err(StoreError::Invalid("stored source ID is invalid"));
    }
    Ok(value)
}

fn decode_session_bytes(bytes: &[u8]) -> Result<String> {
    let value = std::str::from_utf8(bytes)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?
        .to_owned();
    v2_identity::validate_session_id(&value)
        .map_err(|_| StoreError::Invalid("stored session ID is invalid"))?;
    Ok(value)
}

struct FactKeys<'a> {
    source_key: i64,
    session_key: i64,
    source_id: &'a str,
}

fn gap_floor(
    connection: &Connection,
    cache: &mut GapCache,
    source_key: i64,
    watermark: i64,
) -> Result<i64> {
    if let Some(gap) = cache.gaps.get(&source_key) {
        return Ok(*gap);
    }
    #[cfg(test)]
    let trace_gap = roster_work::begin_query();
    let gap: i64 = connection.query_row(
        v2_indexes::SOURCE_GAP_SQL,
        params![source_key, watermark],
        |row| row.get(0),
    )?;
    #[cfg(test)]
    roster_work::finish_query(roster_work::QueryPoint::GapFloor, trace_gap);
    cache.gaps.insert(source_key, gap);
    Ok(gap)
}

// Test-only diagnostic: one bounded current roster page is at most 200 keys,
// so its four bind values per key plus the shared watermark fit SQLite's
// portable 999-variable floor. No production query path calls this helper.
#[cfg(test)]
fn batch_main_lifecycle_max_sequences(
    connection: &Connection,
    rows: &[&CurrentSummaryRow],
    watermark: i64,
    gaps: &mut GapCache,
) -> Result<BTreeMap<(i64, i64), Option<i64>>> {
    if rows.len() > MAX_SESSION_PAGE_SIZE {
        return Err(StoreError::Invalid(
            "batched max-sequence page exceeds the session page limit",
        ));
    }
    if rows.len().saturating_mul(4).saturating_add(1) > 999 {
        return Err(StoreError::Invalid(
            "batched max-sequence page exceeds the SQL bind limit",
        ));
    }
    let mut values = Vec::with_capacity(rows.len().saturating_mul(4).saturating_add(1));
    let mut keys = BTreeSet::new();
    let mut sql = String::from("WITH page(session_key, source_key, source_id, gap) AS (VALUES ");
    for (index, row) in rows.iter().enumerate() {
        let source_key = row
            .source_key
            .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
        let session_key = row
            .session_key
            .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
        let _source_id = parse_harness_id(&row.source_id)?;
        validate_identifier(&row.session_id, MAX_SESSION_KEY_BYTES, "session ID")?;
        if !keys.insert((source_key, session_key)) {
            return Err(StoreError::Invalid("duplicate roster fact key"));
        }
        let gap = gap_floor(connection, gaps, source_key, watermark)?;
        let first = index * 4 + 1;
        if index != 0 {
            sql.push(',');
        }
        write!(
            sql,
            "(?{first}, ?{}, ?{}, ?{})",
            first + 1,
            first + 2,
            first + 3,
        )
        .expect("writing SQL placeholders to a string cannot fail");
        values.extend([
            Value::Integer(session_key),
            Value::Integer(source_key),
            Value::Text(row.source_id.clone()),
            Value::Integer(gap),
        ]);
    }
    if rows.is_empty() {
        return Ok(BTreeMap::new());
    }
    let watermark_param = rows.len() * 4 + 1;
    write!(
        sql,
        ") SELECT page.source_key, page.session_key, MAX(lifecycle.history_sequence) \
         FROM page \
         LEFT JOIN agenturm_observations AS lifecycle \
           INDEXED BY agenturm_session_facts_by_kind \
           ON lifecycle.session_key = page.session_key \
          AND lifecycle.source_key = page.source_key \
          AND lifecycle.kind_code IN (9, 19) AND lifecycle.kind_code = 9 \
          AND lifecycle.worker_id IS NULL \
          AND lifecycle.history_sequence <= ?{watermark_param} \
          AND lifecycle.history_sequence >= page.gap \
          AND lifecycle.turn_id IS NOT NULL \
          AND NOT EXISTS ( \
              SELECT 1 FROM agenturm_observations AS correction \
              WHERE correction.source_key = lifecycle.source_key \
                AND correction.event_id = lifecycle.event_id \
                AND correction.revision > lifecycle.revision \
                AND correction.history_sequence <= ?{watermark_param}) \
          AND NOT EXISTS ( \
              SELECT 1 FROM agenturm_retired_observations AS retired \
              WHERE retired.source_id = page.source_id \
                AND retired.event_id = lifecycle.event_id \
                AND retired.revision > lifecycle.revision) \
         GROUP BY page.source_key, page.session_key, page.source_id, page.gap"
    )
    .expect("writing the bounded batch query to a string cannot fail");
    values.push(Value::Integer(watermark));

    let trace = roster_work::begin_query();
    let mut statement = connection.prepare(&sql)?;
    let rows = statement
        .query_map(params_from_iter(values), |row| {
            Ok((
                (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?),
                row.get::<_, Option<i64>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    roster_work::finish_query(roster_work::QueryPoint::MaxSequence, trace);

    let mut result = BTreeMap::new();
    for (key, sequence) in rows {
        if result.insert(key, sequence).is_some() {
            return Err(StoreError::Invalid("duplicate batched lifecycle fact row"));
        }
    }
    if result.len() != keys.len() {
        return Err(StoreError::Invalid("batched lifecycle fact row is missing"));
    }
    Ok(result)
}

// Presence intentionally ignores watermark, correction and retention filters.
// A false positive only repeats the ordinary query; a miss proves that no
// row can satisfy it within this fenced SQLite read.
#[cfg(test)]
fn probe_worker_presence(
    connection: &Connection,
    rows: &[CurrentSummaryRow],
) -> Result<BTreeSet<(i64, i64)>> {
    if rows.len() > MAX_SESSION_PAGE_SIZE || rows.len().saturating_mul(2) > 999 {
        return Err(StoreError::Invalid(
            "worker-presence probe exceeds page/bind cap",
        ));
    }
    if rows.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut values = Vec::with_capacity(rows.len() * 2);
    let mut sql = String::from("WITH page(source_key, session_key) AS (VALUES ");
    for (index, row) in rows.iter().enumerate() {
        let source_key = row
            .source_key
            .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
        let session_key = row
            .session_key
            .ok_or(StoreError::Invalid("stored session identity is invalid"))?;
        if index != 0 {
            sql.push(',');
        }
        sql.push_str("(?, ?)");
        values.extend([source_key, session_key]);
    }
    sql.push_str(
        ") SELECT page.source_key, page.session_key FROM page WHERE EXISTS (
        SELECT 1 FROM agenturm_observations AS lifecycle
        INDEXED BY agenturm_worker_lifecycles_by_session
        WHERE lifecycle.session_key = page.session_key AND lifecycle.source_key = page.source_key
          AND lifecycle.worker_id IS NOT NULL AND lifecycle.turn_id IS NOT NULL
          AND lifecycle.kind_code = 9)",
    );
    let trace = roster_work::begin_query();
    let mut statement = connection.prepare(&sql)?;
    let present = statement
        .query_map(params_from_iter(values), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    roster_work::finish_query(roster_work::QueryPoint::WorkerPresence, trace);
    Ok(present)
}

fn load_facts(
    connection: &Connection,
    keys: FactKeys<'_>,
    watermark: i64,
    gaps: &mut GapCache,
    #[cfg(test)] batched_max_sequences: Option<&BTreeMap<(i64, i64), Option<i64>>>,
    #[cfg(test)] read_worker: bool,
) -> Result<SessionFacts> {
    let gap = gap_floor(connection, gaps, keys.source_key, watermark)?;
    #[cfg(test)]
    let max_sequence: Option<i64> = if let Some(batched) = batched_max_sequences {
        *batched
            .get(&(keys.source_key, keys.session_key))
            .ok_or(StoreError::Invalid("batched max-sequence entry is missing"))?
    } else {
        let trace_max_sequence = roster_work::begin_query();
        let value = connection.query_row(
            MAIN_LIFECYCLE_MAX_SEQUENCE_SQL,
            params![
                keys.session_key,
                keys.source_key,
                watermark,
                gap,
                keys.source_id
            ],
            |row| row.get(0),
        )?;
        roster_work::finish_query(roster_work::QueryPoint::MaxSequence, trace_max_sequence);
        value
    };
    #[cfg(not(test))]
    let max_sequence: Option<i64> = connection.query_row(
        MAIN_LIFECYCLE_MAX_SEQUENCE_SQL,
        params![
            keys.session_key,
            keys.source_key,
            watermark,
            gap,
            keys.source_id
        ],
        |row| row.get(0),
    )?;
    let (top_turn, top_sequence, runner_sequence) = if let Some(top_sequence) = max_sequence {
        let mut top_statement = connection.prepare_cached(MAIN_LIFECYCLE_TOP_ROWS_SQL)?;
        #[cfg(test)]
        let trace_top_rows = roster_work::begin_query();
        let top_rows = top_statement
            .query_map(
                params![
                    keys.session_key,
                    keys.source_key,
                    watermark,
                    gap,
                    keys.source_id,
                    top_sequence
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        #[cfg(test)]
        roster_work::finish_query(roster_work::QueryPoint::TopRows, trace_top_rows);
        let top_turn = top_rows
            .first()
            .map(|(turn, _)| turn.clone())
            .ok_or(StoreError::Invalid("stored session lifecycle is invalid"))?;
        let runner_sequence = match top_rows.get(1) {
            Some((_, sequence)) => Some(*sequence),
            None => {
                #[cfg(test)]
                let trace_runner = roster_work::begin_query();
                let runner = connection.query_row(
                    MAIN_LIFECYCLE_RUNNER_SQL,
                    params![
                        keys.session_key,
                        keys.source_key,
                        watermark,
                        gap,
                        keys.source_id,
                        top_sequence
                    ],
                    |row| row.get(0),
                )?;
                #[cfg(test)]
                roster_work::finish_query(roster_work::QueryPoint::Runner, trace_runner);
                runner
            }
        };
        (Some(top_turn), Some(top_sequence), runner_sequence)
    } else {
        (None, None, None)
    };
    let mut candidate_statement = connection.prepare_cached(MAIN_LIFECYCLE_CANDIDATES_SQL)?;
    #[cfg(test)]
    let trace_candidates = roster_work::begin_query();
    let candidates = candidate_statement
        .query_map(
            params![
                keys.session_key,
                keys.source_key,
                watermark,
                gap,
                keys.source_id,
                top_turn.as_deref(),
                runner_sequence,
                top_sequence
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    #[cfg(test)]
    roster_work::finish_query(roster_work::QueryPoint::Candidates, trace_candidates);
    let mut decoded_candidates = Vec::with_capacity(candidates.len());
    for (kind_json, kind_code, state_code, observed_at, worker_id, turn_id, sequence) in candidates
    {
        let lifecycle = decode_lifecycle(
            &kind_json,
            kind_code,
            state_code,
            observed_at,
            worker_id,
            turn_id,
            "stored session lifecycle is invalid",
        )?;
        decoded_candidates.push(RawLifecycle {
            lifecycle,
            history_sequence: sequence,
        });
    }
    let lifecycle = match decoded_candidates.as_slice() {
        [] => None,
        [first] => Some(first.lifecycle.clone()),
        [first, second, ..] => {
            if first.lifecycle.observed_at_unix_ns == second.lifecycle.observed_at_unix_ns
                && first.history_sequence == second.history_sequence
                && first.lifecycle.state != second.lifecycle.state
            {
                None
            } else {
                Some(first.lifecycle.clone())
            }
        }
    };

    #[cfg(not(test))]
    let read_worker = true;
    let worker_rows = if read_worker {
        let mut worker_statement = connection.prepare_cached(WORKER_LIFECYCLE_SQL)?;
        #[cfg(test)]
        let trace_worker = roster_work::begin_query();
        let rows = worker_statement
            .query_map(
                params![
                    keys.session_key,
                    keys.source_key,
                    watermark,
                    gap,
                    keys.source_id
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        #[cfg(test)]
        roster_work::finish_query(roster_work::QueryPoint::Worker, trace_worker);
        rows
    } else {
        Vec::new()
    };
    let mut worker_lifecycles = Vec::new();
    let mut worker_lifecycles_truncated = false;
    let mut seen_workers = BTreeSet::new();
    for (kind_json, kind_code, state_code, observed_at, worker_id, turn_id) in worker_rows {
        let (Some(worker_id), Some(turn_id)) = (worker_id, turn_id) else {
            continue;
        };
        if !seen_workers.insert((worker_id.clone(), turn_id.clone())) {
            continue;
        }
        if worker_lifecycles.len() == 64 {
            worker_lifecycles_truncated = true;
            break;
        }
        let lifecycle = decode_lifecycle(
            &kind_json,
            kind_code,
            state_code,
            observed_at,
            Some(worker_id),
            Some(turn_id),
            "stored worker lifecycle is invalid",
        )?;
        worker_lifecycles.push(lifecycle);
    }

    #[cfg(test)]
    let trace_relationship = roster_work::begin_query();
    let relationship_turn = top_turn.as_deref();
    let relationship_params = params![
        keys.session_key,
        keys.source_key,
        watermark,
        keys.source_id,
        relationship_turn,
        runner_sequence,
        top_sequence
    ];
    let read_relationship = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    let uncached =
        || connection.query_row(RELATIONSHIP_SQL, relationship_params, read_relationship);
    #[cfg(test)]
    let relationship: Option<(String, i64, Option<i64>)> =
        if roster_work::cache_relationship_enabled() {
            connection
                .prepare_cached(RELATIONSHIP_SQL)?
                .query_row(relationship_params, read_relationship)
        } else {
            uncached()
        }
        .optional()?;
    #[cfg(not(test))]
    let relationship: Option<(String, i64, Option<i64>)> = uncached().optional()?;
    #[cfg(test)]
    roster_work::finish_query(roster_work::QueryPoint::Relationship, trace_relationship);
    let (parent_session_id, relationship_kind) = match relationship {
        Some((kind_json, kind_code, state_code)) => {
            let kind = v2_kind::decode_kind_fields(kind_code, state_code, &kind_json)
                .map_err(|_| StoreError::Invalid("stored session relationship is invalid"))?;
            match kind {
                KernelObservationKind::Relationship {
                    relationship_kind,
                    parent_session_id,
                } => (Some(parent_session_id), Some(relationship_kind)),
                _ => {
                    return Err(StoreError::Invalid(
                        "stored session relationship is invalid",
                    ));
                }
            }
        }
        None => (None, None),
    };
    Ok(SessionFacts {
        lifecycle,
        worker_lifecycles,
        worker_lifecycles_truncated,
        parent_session_id,
        relationship_kind,
    })
}

fn decode_lifecycle(
    kind_json: &str,
    kind_code: i64,
    state_code: Option<i64>,
    observed_at: i64,
    worker_id: Option<String>,
    turn_id: Option<String>,
    label: &'static str,
) -> Result<SessionLifecycle> {
    let observed_at_unix_ns = u64::try_from(observed_at)
        .map_err(|_| StoreError::Invalid("stored session timestamp is invalid"))?;
    let kind = v2_kind::decode_kind_fields(kind_code, state_code, kind_json)
        .map_err(|_| StoreError::Invalid(label))?;
    let KernelObservationKind::Lifecycle { state, reason_code } = kind else {
        return Err(StoreError::Invalid(label));
    };
    Ok(SessionLifecycle {
        observed_at_unix_ns,
        state,
        reason_code,
        worker_id,
        turn_id,
    })
}

pub(crate) fn recompute_session_summaries(
    connection: &Connection,
    keys: &[(String, String)],
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    with_read_fence(connection, |connection| {
        let mut recompute = connection.prepare_cached(
            "SELECT COUNT(*), MAX(observed_at_unix_ns), MAX(history_sequence)
             FROM agenturm_observations
             WHERE source_key = ?1 AND session_key = ?2",
        )?;
        let mut update = connection.prepare_cached(
            "INSERT INTO agenturm_session_summaries
                (source_id, session_id, last_activity_unix_ns, observation_count,
                 latest_sequence)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(source_id, session_id) DO UPDATE SET
                last_activity_unix_ns = excluded.last_activity_unix_ns,
                observation_count = excluded.observation_count,
                latest_sequence = excluded.latest_sequence",
        )?;
        let mut delete = connection.prepare_cached(
            "DELETE FROM agenturm_session_summaries WHERE source_id = ?1 AND session_id = ?2",
        )?;
        let unique: BTreeSet<&(String, String)> = keys.iter().collect();
        for (source_id, session_id) in unique {
            let source_key =
                v2_identity::lookup_source(connection, source_id).map_err(map_identity_error)?;
            let session_key = match source_key {
                Some(source_key) => v2_identity::lookup_session(connection, source_key, session_id)
                    .map_err(map_identity_error)?,
                None => None,
            };
            let (count, time, sequence): (i64, Option<i64>, Option<i64>) =
                match (source_key, session_key) {
                    (Some(source_key), Some(session_key)) => recompute.query_row(
                        params![source_key.sql_value(), session_key.sql_value()],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )?,
                    _ => (0, None, None),
                };
            if count <= 0 {
                delete.execute(params![source_id, session_id])?;
            } else {
                let time =
                    time.ok_or(StoreError::Invalid("stored session timestamp is invalid"))?;
                let sequence =
                    sequence.ok_or(StoreError::Invalid("stored session sequence is invalid"))?;
                update.execute(params![source_id, session_id, time, count, sequence])?;
            }
        }
        Ok(())
    })
}

fn parse_harness_id(value: &str) -> Result<ExtensionId> {
    validate_identifier(value, MAX_SOURCE_ID_BYTES, "harness ID")?;
    ExtensionId::parse(value).map_err(|_| StoreError::Invalid("harness ID"))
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
        _ => StoreError::Invalid("compact roster read failed"),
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

#[cfg(test)]
#[path = "v2_c08_tests.rs"]
mod c08_tests;
