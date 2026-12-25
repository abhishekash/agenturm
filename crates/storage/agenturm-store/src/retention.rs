//! Explicit observation retention. Receipts and source checkpoints outlive
//! their observation rows so exact replay and restart remain deterministic.

use crate::retention_plan::{
    RetentionAge, RetentionCandidate, RetentionDisposition, RetentionFactSnapshot,
    RetentionPlanContext, RetentionProtectionSnapshot, classify_bounded,
    retention_category_for_kind,
};
use crate::storage_profile::StorageCategory;
use crate::{
    ObservationIdentity, ObservationKind, Result, SCHEMA_VERSION, Store, StoreError,
    StoredObservation, StoredScope,
};
use agenturm_kernel::{ReadIncarnation, ReadSnapshot};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const MAX_RETENTION_BATCH_RECORDS: usize = 500;

/// Keep this predicate aligned with `observation_age_time`. `request_id`
/// identifies the batch that first admitted the observation revision.
const PRUNABLE_OBSERVATION: &str = "observed_at_unix_ns < ?1 AND NOT EXISTS (
    SELECT 1 FROM agenturm_history_batches AS batch
    WHERE batch.request_id = agenturm_observations.request_id
      AND batch.admitted_at_unix_ns >= ?1
      AND agenturm_observations.observed_at_unix_ns = 0
      AND agenturm_observations.revision = 0
      AND agenturm_observations.scope = 'session'
      AND agenturm_observations.turn_id IS NULL
      AND agenturm_observations.operation_id IS NULL
      AND json_extract(agenturm_observations.kind_json, '$.kind') = 'activity'
      AND json_extract(agenturm_observations.kind_json, '$.category') = 'session_discovered'
)";

pub(super) fn batch_admission_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_nanos()).ok())
        .unwrap_or(0)
}

pub(super) fn observation_age_time(
    observation: &StoredObservation,
    observed_at: i64,
    admitted_at: i64,
) -> i64 {
    // Only neutral session discovery can age by admission time when its
    // native timestamp is unknown. Its reported timestamp stays unchanged.
    if observed_at == 0
        && observation.revision == 0
        && observation.identity.scope == StoredScope::Session
        && observation.identity.turn_id.is_none()
        && observation.identity.operation_id.is_none()
        && matches!(&observation.kind, ObservationKind::Activity { category } if category == "session_discovered")
    {
        admitted_at
    } else {
        observed_at
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionOutcome {
    pub cutoff_unix_ns: u64,
    pub removed_observations: usize,
    pub minimum_snapshot_id: ReadSnapshot,
}

#[derive(Default)]
pub(super) struct RetentionState {
    pub cutoff_unix_ns: i64,
    pub snapshot_offset: i64,
    pub minimum_snapshot_id: i64,
}

/// Stable primary-key position of the last observation consumed by a bounded
/// retention transaction. A resumed worker continues after this key.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetentionCursor {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RetentionBatchOutcome {
    pub removed_observations: usize,
    pub cursor: Option<RetentionCursor>,
    pub exhausted: bool,
}

pub(super) fn create_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE agenturm_retention_state (
            singleton INTEGER PRIMARY KEY NOT NULL CHECK (singleton = 1),
            cutoff_unix_ns INTEGER NOT NULL CHECK (cutoff_unix_ns >= 0),
            snapshot_offset INTEGER NOT NULL CHECK (snapshot_offset >= 0),
            minimum_snapshot_id INTEGER NOT NULL CHECK (minimum_snapshot_id >= snapshot_offset)
        );
        INSERT INTO agenturm_retention_state VALUES (1, 0, 0, 0);
        CREATE TABLE agenturm_retired_observations (
            source_id TEXT NOT NULL,
            event_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK (revision >= 0),
            event_digest TEXT NOT NULL,
            PRIMARY KEY (source_id, event_id, revision)
        );",
    )?;
    Ok(())
}

pub(super) fn read_state(connection: &Connection) -> Result<RetentionState> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        8 | 9 => Ok(RetentionState::default()),
        10..=SCHEMA_VERSION => connection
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
            .map_err(Into::into),
        _ => Err(StoreError::UnsupportedSchema(version)),
    }
}

pub(super) fn receipt_head(connection: &Connection) -> Result<i64> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let sql = if version >= 17 {
        "SELECT max(
            COALESCE((SELECT MAX(sequence) FROM agenturm_history_batches), 0),
            COALESCE((SELECT MAX(sequence) FROM agenturm_eval_detail_admissions), 0)
        )"
    } else {
        "SELECT COALESCE(MAX(sequence), 0) FROM agenturm_history_batches"
    };
    connection
        .query_row(sql, [], |row| row.get(0))
        .map_err(Into::into)
}

/// Allocates a watermark for either domain while holding the history writer transaction.
pub(super) fn next_receipt_sequence(connection: &Connection) -> Result<i64> {
    let next = receipt_head(connection)?
        .checked_add(1)
        .ok_or(StoreError::Invalid("history snapshot ID is exhausted"))?;
    snapshot_id(next, read_state(connection)?.snapshot_offset)?;
    Ok(next)
}

pub(super) fn snapshot_id(receipt_sequence: i64, offset: i64) -> Result<i64> {
    receipt_sequence
        .checked_add(offset)
        .ok_or(StoreError::Invalid("history snapshot ID is exhausted"))
}

pub(super) fn read_incarnation(connection: &Connection) -> Result<Option<ReadIncarnation>> {
    connection
        .query_row(
            "SELECT CASE WHEN typeof(value) = 'text' AND length(CAST(value AS BLOB)) = 32
                      THEN value ELSE '' END
             FROM agenturm_store_meta WHERE key = 'read_incarnation'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| value.parse().map_err(StoreError::Invalid))
        .transpose()
}

pub(super) fn renew_read_incarnation(connection: &Connection) -> Result<()> {
    connection.execute(
        "INSERT INTO agenturm_store_meta(key, value)
         VALUES ('read_incarnation', lower(hex(randomblob(16))))
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [],
    )?;
    set_execution_clock_floor(connection, receipt_head(connection)?)
}

pub(super) fn execution_clock_floor(connection: &Connection) -> Result<Option<i64>> {
    if read_incarnation(connection)?.is_none() {
        return Ok(Some(0));
    }
    connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key='execution_clock_floor'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|value| {
            value
                .parse::<i64>()
                .ok()
                .filter(|floor| *floor >= 0)
                .ok_or(StoreError::Invalid("invalid execution clock floor"))
        })
        .transpose()
}

pub(super) fn set_execution_clock_floor(connection: &Connection, floor: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO agenturm_store_meta(key,value) VALUES ('execution_clock_floor',?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [floor.to_string()],
    )?;
    Ok(())
}

/// Resolves a read snapshot inside the transaction that reads the result rows.
pub(super) fn resolve_read_snapshot(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64)> {
    let (snapshot, sequence, _) = resolve_read_snapshot_with_currentness(connection, requested)?;
    Ok((snapshot, sequence))
}

pub(super) fn resolve_read_snapshot_with_currentness(
    connection: &Connection,
    requested: Option<ReadSnapshot>,
) -> Result<(ReadSnapshot, i64, bool)> {
    let incarnation = read_incarnation(connection)?;
    if requested.is_some_and(|id| id.incarnation() != incarnation) {
        return Err(StoreError::SnapshotReplaced);
    }
    let state = read_state(connection)?;
    let newest = snapshot_id(receipt_head(connection)?, state.snapshot_offset)?;
    let selected = requested
        .map(|snapshot| i64::try_from(snapshot.watermark()))
        .transpose()
        .map_err(|_| StoreError::Invalid("query snapshot ID is invalid"))?
        .unwrap_or(newest);
    if selected > newest {
        return Err(StoreError::Invalid("query snapshot ID is from the future"));
    }
    if selected < state.minimum_snapshot_id {
        return Err(StoreError::ExpiredHistorySnapshot {
            minimum_snapshot_id: ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation),
        });
    }
    Ok((
        ReadSnapshot::new(selected as u64, incarnation),
        selected - state.snapshot_offset,
        selected == newest,
    ))
}

impl Store {
    /// Checks the exact retained revision against the snapshot's receipt
    /// watermark. Call within the same fence as the disclosure it guards.
    pub fn contains_observation_at_snapshot(
        &self,
        source: &agenturm_kernel::ExtensionId,
        event_id: &str,
        revision: u32,
        snapshot_id: ReadSnapshot,
    ) -> Result<bool> {
        crate::validate_identifier(event_id, crate::MAX_EVENT_ID_BYTES, "event ID")?;
        let (_, watermark) = resolve_read_snapshot(&self.connection, Some(snapshot_id))?;
        Ok(self.connection.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM agenturm_observations AS observation
                JOIN agenturm_history_batches AS batch USING (request_id)
                WHERE observation.source_id = ?1 AND observation.event_id = ?2
                  AND observation.revision = ?3 AND batch.sequence <= ?4
            )",
            params![source.as_str(), event_id, revision, watermark],
            |row| row.get(0),
        )?)
    }

    /// Does any retained revision of this exact source/session/worker event exist
    /// at the pinned watermark? No payload is selected. Unlike a revision proof
    /// this witnesses the owner, not a particular recorded action or outcome.
    pub fn contains_owner_event_at_snapshot(
        &self,
        source: &agenturm_kernel::ExtensionId,
        session: &str,
        worker: Option<&str>,
        event_id: &str,
        snapshot: ReadSnapshot,
    ) -> Result<bool> {
        crate::validate_identifier(event_id, crate::MAX_EVENT_ID_BYTES, "event ID")?;
        let tx = self.connection.unchecked_transaction()?;
        let (_, watermark) = resolve_read_snapshot(&tx, Some(snapshot))?;
        let mut stmt = tx.prepare_cached(
            "SELECT 1 FROM agenturm_observations o JOIN agenturm_history_batches h USING (request_id)
             WHERE o.source_id=?1 AND o.event_id=?2 AND o.scope='session'
               AND o.session_id=?3 AND o.worker_id IS ?4 AND h.sequence<=?5 LIMIT 1"
        )?;
        Ok(stmt.exists(params![
            source.as_str(),
            event_id,
            session,
            worker,
            watermark
        ])?)
    }

    /// Atomically removes observations strictly older than the supplied cutoff.
    /// Unknown-time neutral session discovery ages from its first admission.
    /// Equal cutoffs are idempotent and lowering the cutoff is an error.
    /// Later batches still advance their checkpoint when an observation falls
    /// below the cutoff. The store retains each expired event's source, ID,
    /// revision and digest to preserve conflicts and replay semantics. Request
    /// receipts are retained in full. Raising the cutoff expires earlier
    /// snapshot IDs, including if no observations fall below the new cutoff.
    /// On Linux the caller must open a persistent writable store.
    /// This is logical cleanup of the live store. Existing backups and SQLite
    /// file space can still contain the prior data.
    pub fn prune_observations_before(&mut self, cutoff_unix_ns: u64) -> Result<RetentionOutcome> {
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::WriterLease(std::io::Error::other(
                "retention requires a writer lease",
            )));
        }
        self.verify_write_admission()?;

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = prune_in(&transaction, cutoff_unix_ns)?;
        transaction.commit()?;
        Ok(outcome)
    }
}

struct SelectedObservation {
    source_id: String,
    event_id: String,
    revision: u32,
    session_id: Option<String>,
    request_id: String,
}

/// Removes at most `limit` eligible observations for one batch. Caller owns an
/// immediate transaction and has verified the writer lease. Selected rows are
/// read in primary-key order into a bounded vector, retired and removed
/// atomically with their affected summaries, request intervals, payloads and
/// proofs. The cursor is returned for caller-owned durable progress.
pub(super) fn prune_bounded_in(
    transaction: &Transaction<'_>,
    cutoff_unix_ns: u64,
    mut cursor: Option<RetentionCursor>,
    limit: usize,
) -> Result<RetentionBatchOutcome> {
    if !(1..=MAX_RETENTION_BATCH_RECORDS).contains(&limit) {
        return Err(StoreError::Invalid(
            "retention maintenance batch limit must be 1..=500",
        ));
    }
    let cutoff = i64::try_from(cutoff_unix_ns)
        .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let select_sql = format!(
        "SELECT source_id, event_id, revision, session_id, request_id
         FROM agenturm_observations
         WHERE {PRUNABLE_OBSERVATION}
           AND (?2 IS NULL OR (source_id, event_id, revision) > (?2, ?3, ?4))
         ORDER BY source_id, event_id, revision
         LIMIT ?5"
    );
    let mut remaining = limit;
    let mut removed_observations = 0usize;
    let mut exhausted = false;
    let mut affected_sessions = BTreeSet::<(String, String)>::new();
    let mut affected_requests = BTreeSet::<String>::new();

    while remaining > 0 {
        let requested = remaining;
        let rows = {
            let mut statement = transaction.prepare_cached(&select_sql)?;
            let cursor_source = cursor.as_ref().map(|cursor| cursor.source_id.as_str());
            let cursor_event = cursor.as_ref().map(|cursor| cursor.event_id.as_str());
            let cursor_revision = cursor.as_ref().map(|cursor| i64::from(cursor.revision));
            let mapped = statement.query_map(
                params![
                    cutoff,
                    cursor_source,
                    cursor_event,
                    cursor_revision,
                    i64::try_from(requested)
                        .map_err(|_| StoreError::Invalid("retention batch budget is invalid"))?,
                ],
                |row| {
                    let revision: i64 = row.get(2)?;
                    let revision = u32::try_from(revision).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Integer,
                            Box::new(error),
                        )
                    })?;
                    Ok(SelectedObservation {
                        source_id: row.get(0)?,
                        event_id: row.get(1)?,
                        revision,
                        session_id: row.get(3)?,
                        request_id: row.get(4)?,
                    })
                },
            )?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if rows.is_empty() {
            if cursor.is_some() {
                // Wrap once to catch rows admitted below an earlier cursor
                // while this job was paused between opportunities.
                cursor = None;
                continue;
            }
            exhausted = true;
            break;
        }
        let cursor_was_some = cursor.is_some();
        let selected = rows.len();
        for row in &rows {
            transaction.execute(
                "INSERT OR IGNORE INTO agenturm_retired_observations
                    (source_id, event_id, revision, event_digest)
                 SELECT source_id, event_id, revision, event_digest
                 FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
                params![row.source_id, row.event_id, i64::from(row.revision)],
            )?;
            transaction.execute(
                "UPDATE agenturm_telemetry_payloads SET payload_json = NULL
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3
                   AND payload_json IS NOT NULL",
                params![row.source_id, row.event_id, i64::from(row.revision)],
            )?;
            let deleted = transaction.execute(
                "DELETE FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
                params![row.source_id, row.event_id, i64::from(row.revision)],
            )?;
            if deleted != 1 {
                return Err(StoreError::Invalid(
                    "retention batch changed an unexpected observation count",
                ));
            }
            if let Some(session_id) = &row.session_id {
                affected_sessions.insert((row.source_id.clone(), session_id.clone()));
            }
            affected_requests.insert(row.request_id.clone());
        }
        removed_observations += selected;
        remaining -= selected;
        cursor = rows.last().map(|row| RetentionCursor {
            source_id: row.source_id.clone(),
            event_id: row.event_id.clone(),
            revision: row.revision,
        });
        if selected < requested {
            if cursor_was_some {
                cursor = None;
                continue;
            }
            exhausted = true;
            break;
        }
    }

    let head = receipt_head(transaction)?;
    if removed_observations > 0 {
        let affected_sessions = affected_sessions.into_iter().collect::<Vec<_>>();
        crate::request_index::rebuild(transaction, &affected_sessions, head)?;
        crate::session_catalog::backfill::recompute_removed_keys(transaction, &affected_sessions)?;
        crate::eval_outcome::purge_unretained(transaction)?;
        crate::eval_detail::purge_unretained(transaction)?;
        for request_id in affected_requests {
            transaction.execute(
                "DELETE FROM agenturm_content_cursor_proofs AS proof
                 WHERE proof.request_id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations AS observation
                       WHERE observation.request_id = proof.request_id
                         AND ((json_extract(observation.kind_json, '$.kind') = 'message'
                               AND json_extract(observation.kind_json, '$.role') = 'user')
                           OR json_extract(observation.kind_json, '$.kind')
                               IN ('mcp_call', 'file_edit', 'file_change')
                           OR (json_extract(observation.kind_json, '$.kind') = 'tool'
                               AND json_extract(observation.kind_json, '$.category') = 'shell'))
                   )",
                [request_id],
            )?;
        }
    }
    crate::request_index::discard_old_intervals(transaction, head)?;
    Ok(RetentionBatchOutcome {
        removed_observations,
        cursor,
        exhausted,
    })
}

#[derive(Serialize)]
struct PlannedObservation {
    source_id: String,
    event_id: String,
    revision: u32,
    session_id: Option<String>,
    request_id: String,
    scope: String,
    worker_id: Option<String>,
    turn_id: Option<String>,
    operation_id: Option<String>,
    observed_at_unix_ns: i64,
    kind_json: String,
    admitted_at_unix_ns: i64,
}

fn estimate_planned_row_bytes(row: &PlannedObservation) -> u64 {
    let mut bytes = 0u64;
    for value in [
        row.source_id.len(),
        row.event_id.len(),
        row.scope.len(),
        row.kind_json.len(),
    ] {
        bytes = bytes.saturating_add(value as u64);
    }
    for value in [
        row.session_id.as_ref(),
        row.worker_id.as_ref(),
        row.turn_id.as_ref(),
        row.operation_id.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        bytes = bytes.saturating_add(value.len() as u64);
    }
    bytes
}

fn classify_planned_row(
    context: &RetentionPlanContext,
    facts: &RetentionFactSnapshot,
    protection: &RetentionProtectionSnapshot,
    row: &PlannedObservation,
) -> RetentionDisposition {
    let scope = match row.scope.as_str() {
        "session" => StoredScope::Session,
        "source" => StoredScope::Source,
        _ => return RetentionDisposition::Retain,
    };
    let Ok(kind) = serde_json::from_str::<ObservationKind>(&row.kind_json) else {
        return RetentionDisposition::Retain;
    };
    let Some(category) = retention_category_for_kind(&kind) else {
        return RetentionDisposition::Retain;
    };
    let Ok(observed_at) = u64::try_from(row.observed_at_unix_ns) else {
        return RetentionDisposition::Retain;
    };
    let observation = StoredObservation {
        event_id: row.event_id.clone(),
        revision: row.revision,
        identity: ObservationIdentity {
            scope,
            session_id: row.session_id.clone(),
            worker_id: row.worker_id.clone(),
            turn_id: row.turn_id.clone(),
            operation_id: row.operation_id.clone(),
        },
        observed_at_unix_ns: observed_at,
        kind,
    };
    let candidate = RetentionCandidate {
        category,
        age: RetentionAge::from_observation(
            &observation,
            row.observed_at_unix_ns,
            row.admitted_at_unix_ns,
        ),
        estimated_bytes: estimate_planned_row_bytes(row),
        protection: protection.protection_for(
            &row.source_id,
            row.session_id.as_deref(),
            row.worker_id.as_deref(),
            row.turn_id.as_deref(),
            &row.event_id,
            row.revision,
        ),
        active_turn: row
            .session_id
            .as_deref()
            .is_some_and(|session| facts.active_session(&row.source_id, session)),
        mandatory_replay_key: false,
        aggregate_complete: facts.aggregate_complete(&row.source_id, row.session_id.as_deref()),
        summary_coverage_complete: facts
            .summary_coverage_complete(&row.source_id, row.session_id.as_deref()),
        compression_eligible: false,
    };
    match classify_bounded(context, std::slice::from_ref(&candidate), 1) {
        Ok(plan) => plan
            .decisions
            .first()
            .map(|decision| decision.disposition)
            .unwrap_or(RetentionDisposition::Retain),
        Err(_) => RetentionDisposition::Retain,
    }
}

/// Removes at most `limit` classifier-eligible observations for one writer
/// batch. Protected, unresolved, active, mandatory-replay, and incomplete
/// aggregate/summary candidates consume bounded progress but are never
/// deleted. Caller owns the immediate transaction and writer lease.
pub(super) fn prune_bounded_classified_in(
    transaction: &Transaction<'_>,
    context: &RetentionPlanContext,
    facts: &RetentionFactSnapshot,
    protection: &RetentionProtectionSnapshot,
    cursor: Option<RetentionCursor>,
    limit: usize,
) -> Result<RetentionBatchOutcome> {
    let batch = plan_classified_batch(transaction, context, facts, protection, cursor, limit)?;
    apply_classified_batch(transaction, batch)
}

/// Kept inside the Store: only counts and a snapshot fingerprint leave the writer.
#[derive(Serialize)]
pub(super) struct ClassifiedBatch {
    rows: Vec<PlannedObservation>,
    pub scanned: usize,
    pub cursor: Option<RetentionCursor>,
    pub exhausted: bool,
}

impl ClassifiedBatch {
    pub fn eligible(&self) -> usize {
        self.rows.len()
    }

    pub fn eligible_by_category(&self) -> Result<std::collections::BTreeMap<&'static str, usize>> {
        let mut totals = std::collections::BTreeMap::new();
        for row in &self.rows {
            let kind = serde_json::from_str(&row.kind_json)?;
            let category = retention_category_for_kind(&kind)
                .ok_or(StoreError::Invalid("unrecognized cleanup category"))?;
            *totals.entry(category.as_str()).or_default() += 1;
        }
        Ok(totals)
    }
}

pub(super) fn plan_classified_batch(
    transaction: &Transaction<'_>,
    context: &RetentionPlanContext,
    facts: &RetentionFactSnapshot,
    protection: &RetentionProtectionSnapshot,
    mut cursor: Option<RetentionCursor>,
    limit: usize,
) -> Result<ClassifiedBatch> {
    if !(1..=MAX_RETENTION_BATCH_RECORDS).contains(&limit) {
        return Err(StoreError::Invalid(
            "retention maintenance batch limit must be 1..=500",
        ));
    }
    let Some(max_cutoff) = StorageCategory::ALL
        .iter()
        .filter_map(|category| context.category_cutoff_unix_ns(*category))
        .max()
    else {
        return Ok(ClassifiedBatch {
            rows: Vec::new(),
            scanned: 0,
            cursor,
            exhausted: true,
        });
    };
    let max_cutoff = i64::try_from(max_cutoff)
        .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let select_sql = format!(
        "SELECT agenturm_observations.source_id, agenturm_observations.event_id,
                agenturm_observations.revision, agenturm_observations.session_id,
                agenturm_observations.request_id, agenturm_observations.scope,
                agenturm_observations.worker_id, agenturm_observations.turn_id,
                agenturm_observations.operation_id, agenturm_observations.observed_at_unix_ns,
                agenturm_observations.kind_json, COALESCE(h.admitted_at_unix_ns, 0)
         FROM agenturm_observations
         LEFT JOIN agenturm_history_batches AS h
           ON h.request_id = agenturm_observations.request_id
         WHERE {PRUNABLE_OBSERVATION}
           AND (?2 IS NULL OR (agenturm_observations.source_id,
                               agenturm_observations.event_id,
                               agenturm_observations.revision) > (?2, ?3, ?4))
         ORDER BY agenturm_observations.source_id,
                  agenturm_observations.event_id,
                  agenturm_observations.revision
         LIMIT ?5"
    );
    let mut rows = {
        let mut statement = transaction.prepare_cached(&select_sql)?;
        let mapped = statement.query_map(
            params![
                max_cutoff,
                cursor.as_ref().map(|cursor| cursor.source_id.as_str()),
                cursor.as_ref().map(|cursor| cursor.event_id.as_str()),
                cursor.as_ref().map(|cursor| i64::from(cursor.revision)),
                i64::try_from(limit)
                    .map_err(|_| StoreError::Invalid("retention batch budget is invalid"))?,
            ],
            |row| {
                let revision: i64 = row.get(2)?;
                let revision = u32::try_from(revision).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Integer,
                        Box::new(error),
                    )
                })?;
                Ok(PlannedObservation {
                    source_id: row.get(0)?,
                    event_id: row.get(1)?,
                    revision,
                    session_id: row.get(3)?,
                    request_id: row.get(4)?,
                    scope: row.get(5)?,
                    worker_id: row.get(6)?,
                    turn_id: row.get(7)?,
                    operation_id: row.get(8)?,
                    observed_at_unix_ns: row.get(9)?,
                    kind_json: row.get(10)?,
                    admitted_at_unix_ns: row.get(11)?,
                })
            },
        )?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let scanned = rows.len();
    if let Some(last) = rows.last() {
        cursor = Some(RetentionCursor {
            source_id: last.source_id.clone(),
            event_id: last.event_id.clone(),
            revision: last.revision,
        });
    }
    rows.retain(|row| {
        classify_planned_row(context, facts, protection, row)
            == RetentionDisposition::EligibleExpiration
    });
    Ok(ClassifiedBatch {
        rows,
        scanned,
        cursor,
        exhausted: scanned < limit,
    })
}

pub(super) fn apply_classified_batch(
    transaction: &Transaction<'_>,
    batch: ClassifiedBatch,
) -> Result<RetentionBatchOutcome> {
    let mut affected_sessions = BTreeSet::<(String, String)>::new();
    let mut affected_requests = BTreeSet::<String>::new();
    let removed_observations = batch.eligible();
    for row in &batch.rows {
        transaction.execute(
            "INSERT OR IGNORE INTO agenturm_retired_observations
                    (source_id, event_id, revision, event_digest)
                 SELECT source_id, event_id, revision, event_digest
                 FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![row.source_id, row.event_id, i64::from(row.revision)],
        )?;
        transaction.execute(
            "UPDATE agenturm_telemetry_payloads SET payload_json = NULL
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3
                   AND payload_json IS NOT NULL",
            params![row.source_id, row.event_id, i64::from(row.revision)],
        )?;
        let deleted = transaction.execute(
            "DELETE FROM agenturm_observations
                 WHERE source_id = ?1 AND event_id = ?2 AND revision = ?3",
            params![row.source_id, row.event_id, i64::from(row.revision)],
        )?;
        if deleted != 1 {
            return Err(StoreError::Invalid(
                "retention batch changed an unexpected observation count",
            ));
        }
        if let Some(session_id) = &row.session_id {
            affected_sessions.insert((row.source_id.clone(), session_id.clone()));
        }
        affected_requests.insert(row.request_id.clone());
    }

    let head = receipt_head(transaction)?;
    if removed_observations > 0 {
        let affected_sessions = affected_sessions.into_iter().collect::<Vec<_>>();
        crate::request_index::rebuild(transaction, &affected_sessions, head)?;
        crate::session_catalog::backfill::recompute_removed_keys(transaction, &affected_sessions)?;
        crate::eval_outcome::purge_unretained(transaction)?;
        crate::eval_detail::purge_unretained(transaction)?;
        for request_id in affected_requests {
            transaction.execute(
                "DELETE FROM agenturm_content_cursor_proofs AS proof
                 WHERE proof.request_id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM agenturm_observations AS observation
                       WHERE observation.request_id = proof.request_id
                         AND ((json_extract(observation.kind_json, '$.kind') = 'message'
                               AND json_extract(observation.kind_json, '$.role') = 'user')
                           OR json_extract(observation.kind_json, '$.kind')
                               IN ('mcp_call', 'file_edit', 'file_change')
                           OR (json_extract(observation.kind_json, '$.kind') = 'tool'
                               AND json_extract(observation.kind_json, '$.category') = 'shell'))
                   )",
                [request_id],
            )?;
        }
    }
    crate::request_index::discard_old_intervals(transaction, head)?;
    Ok(RetentionBatchOutcome {
        removed_observations,
        cursor: batch.cursor,
        exhausted: batch.exhausted,
    })
}

/// Allocates a new visibility barrier and optionally advances the applied
/// cutoff in the same transaction as the caller's retention changes.
pub(super) fn advance_retention_state(
    transaction: &Transaction<'_>,
    cutoff_unix_ns: Option<u64>,
) -> Result<ReadSnapshot> {
    let state = read_state(transaction)?;
    let incarnation = read_incarnation(transaction)?;
    let offset = snapshot_id(state.snapshot_offset, 1)?;
    let barrier = snapshot_id(receipt_head(transaction)?, offset)?;
    let cutoff = match cutoff_unix_ns {
        Some(cutoff) => {
            let cutoff = i64::try_from(cutoff)
                .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
            if cutoff < state.cutoff_unix_ns {
                return Err(StoreError::Invalid("retention cutoff cannot decrease"));
            }
            cutoff
        }
        None => state.cutoff_unix_ns,
    };
    transaction.execute(
        "UPDATE agenturm_retention_state SET cutoff_unix_ns = ?1,
                snapshot_offset = ?2, minimum_snapshot_id = ?3 WHERE singleton = 1",
        params![cutoff, offset, barrier],
    )?;
    Ok(ReadSnapshot::new(barrier as u64, incarnation))
}

/// Caller owns an immediate transaction and has verified the writer lease.
pub(super) fn prune_in(
    transaction: &Transaction<'_>,
    cutoff_unix_ns: u64,
) -> Result<RetentionOutcome> {
    let cutoff = i64::try_from(cutoff_unix_ns)
        .map_err(|_| StoreError::Invalid("retention cutoff exceeds SQLite INTEGER"))?;
    let state = read_state(transaction)?;
    let incarnation = read_incarnation(transaction)?;
    if cutoff < state.cutoff_unix_ns {
        return Err(StoreError::Invalid("retention cutoff cannot decrease"));
    }
    if cutoff == state.cutoff_unix_ns {
        return Ok(RetentionOutcome {
            cutoff_unix_ns,
            removed_observations: 0,
            minimum_snapshot_id: ReadSnapshot::new(state.minimum_snapshot_id as u64, incarnation),
        });
    }

    let mut removed_observations = 0usize;
    let mut cursor = None;
    loop {
        let batch = prune_bounded_in(
            transaction,
            cutoff_unix_ns,
            cursor,
            MAX_RETENTION_BATCH_RECORDS,
        )?;
        removed_observations = removed_observations
            .checked_add(batch.removed_observations)
            .ok_or(StoreError::Invalid("retention removed count overflow"))?;
        cursor = batch.cursor;
        if batch.exhausted {
            break;
        }
    }
    crate::telemetry_payload::purge_before(transaction, cutoff)?;
    crate::native_attention::prune_before(transaction, cutoff)?;
    let minimum_snapshot_id = advance_retention_state(transaction, Some(cutoff_unix_ns))?;
    Ok(RetentionOutcome {
        cutoff_unix_ns,
        removed_observations,
        minimum_snapshot_id,
    })
}
