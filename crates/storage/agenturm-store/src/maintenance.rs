//! Bounded, restartable background maintenance scheduled by the single writer.
//!
//! The scheduler persists one retention job at a time beside the existing
//! retention state. Each scheduling opportunity executes at most one immediate
//! transaction and removes at most `MAX_MAINTENANCE_BATCH_RECORDS` eligible
//! observations. Progress and the visibility barrier commit atomically with
//! the batch so a crash resumes from the last committed cursor and an explicit
//! cancellation stops only at a batch boundary.

use crate::retention_plan::{
    RetentionFactSnapshot, RetentionPlanContext, RetentionProtectionSnapshot,
    load_writer_pending_sessions, read_retention_fact_snapshot,
};
use crate::storage_profile::{
    STORAGE_PROFILE_METADATA_KEY, StorageCategory, StorageProfile, StoreLifecycle,
};
use crate::{AutomaticRetentionPolicy, Result, Store, StoreError, retention};
use agenturm_kernel::{ReadIncarnation, ReadSnapshot};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum eligible observation records removed by one maintenance batch.
pub const MAX_MAINTENANCE_BATCH_RECORDS: usize = 500;

const JOB_KEY: &str = "retention_maintenance_job";
const JOB_VERSION: u32 = 1;
const POLICY_KEY: &str = "automatic_retention";
const POLICY_ORIGIN_KEY: &str = "automatic_retention_origin";
const POLICY_MARKER_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionMaintenanceState {
    Active,
    Completed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionMaintenanceCursor {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionMaintenanceStatus {
    pub state: RetentionMaintenanceState,
    pub cutoff_unix_ns: u64,
    pub cursor: Option<RetentionMaintenanceCursor>,
    pub batches_committed: u64,
    pub removed_observations: u64,
    pub snapshot_barrier: ReadSnapshot,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionMaintenanceStep {
    pub cutoff_unix_ns: Option<u64>,
    pub removed_observations: usize,
    pub committed: bool,
    pub processed_batch: bool,
    pub completed: bool,
    pub cancelled: bool,
    pub minimum_snapshot_id: ReadSnapshot,
    pub status: Option<RetentionMaintenanceStatus>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RetentionMaintenanceJob {
    version: u32,
    state: RetentionMaintenanceState,
    cutoff_unix_ns: u64,
    cursor: Option<RetentionMaintenanceCursor>,
    batches_committed: u64,
    removed_observations: u64,
    snapshot_barrier: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Opportunity {
    Idle,
    Active,
    Start { cutoff_unix_ns: u64 },
    CompleteAlready,
    Cancelled,
    Completed,
}

enum Applied {
    NoWrite(RetentionMaintenanceStep),
    Write(RetentionMaintenanceStep),
}

fn validate_job(job: &RetentionMaintenanceJob) -> Result<()> {
    if job.version != JOB_VERSION {
        return Err(StoreError::Invalid(
            "unsupported retention maintenance job version",
        ));
    }
    i64::try_from(job.cutoff_unix_ns)
        .map_err(|_| StoreError::Invalid("retention maintenance cutoff exceeds SQLite INTEGER"))?;
    if job.snapshot_barrier > i64::MAX as u64 {
        return Err(StoreError::Invalid(
            "retention maintenance snapshot barrier is invalid",
        ));
    }
    Ok(())
}

fn read_job(connection: &Connection) -> Result<Option<RetentionMaintenanceJob>> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [JOB_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let job: RetentionMaintenanceJob = serde_json::from_str(&raw)
        .map_err(|_| StoreError::Invalid("invalid retention maintenance job state"))?;
    validate_job(&job)?;
    Ok(Some(job))
}

fn write_job(connection: &Connection, job: &RetentionMaintenanceJob) -> Result<()> {
    let raw = serde_json::to_string(job)?;
    connection.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![JOB_KEY, raw],
    )?;
    Ok(())
}

pub(super) fn active_job(connection: &Connection) -> Result<bool> {
    Ok(read_job(connection)?.is_some_and(|job| job.state == RetentionMaintenanceState::Active))
}

fn scheduled_cutoff(connection: &Connection, now_unix_ns: u64) -> Result<Option<u64>> {
    let origin_raw: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [POLICY_ORIGIN_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(origin_raw) = origin_raw else {
        return Ok(None);
    };
    let marker_valid = serde_json::from_str::<serde_json::Value>(&origin_raw)
        .ok()
        .is_some_and(|value| {
            value.get("version").and_then(serde_json::Value::as_u64)
                == Some(u64::from(POLICY_MARKER_VERSION))
                && value
                    .get("origin")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|origin| matches!(origin, "user" | "managed_compatibility"))
                && value.as_object().is_some_and(|object| object.len() == 2)
        });
    if !marker_valid {
        return Ok(None);
    }
    let raw: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [POLICY_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let policy: AutomaticRetentionPolicy = serde_json::from_str(&raw)?;
    let policy = policy.validate()?;
    Ok(policy.max_age_ns.map(|age| now_unix_ns.saturating_sub(age)))
}

fn classify_opportunity(connection: &Connection, now_unix_ns: u64) -> Result<Opportunity> {
    let state = retention::read_state(connection)?;
    let applied = state.cutoff_unix_ns.max(0) as u64;
    let job = read_job(connection)?;
    if let Some(job) = &job {
        validate_job(job)?;
        match job.state {
            RetentionMaintenanceState::Active => {
                if job.cutoff_unix_ns <= applied {
                    return Ok(Opportunity::CompleteAlready);
                }
                return Ok(Opportunity::Active);
            }
            RetentionMaintenanceState::Cancelled => {
                if let Some(target) = scheduled_cutoff(connection, now_unix_ns)?
                    && target > applied
                    && target > job.cutoff_unix_ns
                {
                    return Ok(Opportunity::Start {
                        cutoff_unix_ns: target,
                    });
                }
                if job.cutoff_unix_ns <= applied {
                    return Ok(Opportunity::Idle);
                }
                return Ok(Opportunity::Cancelled);
            }
            RetentionMaintenanceState::Completed => {
                if let Some(target) = scheduled_cutoff(connection, now_unix_ns)?
                    && target > applied
                    && target > job.cutoff_unix_ns
                {
                    return Ok(Opportunity::Start {
                        cutoff_unix_ns: target,
                    });
                }
                return Ok(Opportunity::Completed);
            }
        }
    }
    let Some(target) = scheduled_cutoff(connection, now_unix_ns)? else {
        return Ok(Opportunity::Idle);
    };
    if target <= applied {
        return Ok(Opportunity::Idle);
    }
    Ok(Opportunity::Start {
        cutoff_unix_ns: target,
    })
}

fn status_from_job(
    job: &RetentionMaintenanceJob,
    incarnation: Option<ReadIncarnation>,
) -> RetentionMaintenanceStatus {
    RetentionMaintenanceStatus {
        state: job.state,
        cutoff_unix_ns: job.cutoff_unix_ns,
        cursor: job.cursor.clone(),
        batches_committed: job.batches_committed,
        removed_observations: job.removed_observations,
        snapshot_barrier: ReadSnapshot::new(job.snapshot_barrier, incarnation),
    }
}

fn current_status(
    connection: &Connection,
    job: Option<&RetentionMaintenanceJob>,
) -> Result<Option<RetentionMaintenanceStatus>> {
    let Some(job) = job else {
        return Ok(None);
    };
    let incarnation = retention::read_incarnation(connection)?;
    Ok(Some(status_from_job(job, incarnation)))
}

fn current_minimum_snapshot(connection: &Connection) -> Result<ReadSnapshot> {
    let state = retention::read_state(connection)?;
    let incarnation = retention::read_incarnation(connection)?;
    Ok(ReadSnapshot::new(
        state.minimum_snapshot_id.max(0) as u64,
        incarnation,
    ))
}

fn no_write_step(
    connection: &Connection,
    job: Option<&RetentionMaintenanceJob>,
    cancelled: bool,
    completed: bool,
) -> Result<RetentionMaintenanceStep> {
    Ok(RetentionMaintenanceStep {
        cutoff_unix_ns: job.map(|job| job.cutoff_unix_ns),
        removed_observations: 0,
        committed: false,
        processed_batch: false,
        completed,
        cancelled,
        minimum_snapshot_id: current_minimum_snapshot(connection)?,
        status: current_status(connection, job)?,
    })
}

fn writer_plan_context(
    transaction: &Transaction<'_>,
    job_cutoff_unix_ns: u64,
    now_unix_ns: u64,
) -> Result<RetentionPlanContext> {
    let state = retention::read_state(transaction)?;
    let incarnation = retention::read_incarnation(transaction)?;
    let read_watermark = ReadSnapshot::new(state.minimum_snapshot_id.max(0) as u64, incarnation);
    let profile_metadata: Option<String> = transaction
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [STORAGE_PROFILE_METADATA_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let (evaluated_at, applied_cutoff, age_limits, revision) = match profile_metadata {
        Some(metadata) => {
            let effective =
                StorageProfile::resolve_metadata(Some(&metadata), StoreLifecycle::ExistingHistory)
                    .map_err(|_| StoreError::Invalid("storage profile metadata is invalid"))?;
            let mut limits = BTreeMap::new();
            for category in StorageCategory::ALL {
                limits.insert(category, effective.age_limit_ns(category));
            }
            (
                now_unix_ns,
                state.cutoff_unix_ns.max(0) as u64,
                limits,
                effective.version,
            )
        }
        None => {
            // Legacy age policies remain bounded by their explicit maintenance
            // job cutoff until a storage profile is selected.
            let mut limits = BTreeMap::new();
            for category in StorageCategory::ALL {
                limits.insert(category, (!category.is_protected()).then_some(0u64));
            }
            (job_cutoff_unix_ns, job_cutoff_unix_ns, limits, JOB_VERSION)
        }
    };
    RetentionPlanContext::new(
        evaluated_at,
        revision,
        applied_cutoff,
        read_watermark,
        age_limits,
    )
    .map_err(|_| StoreError::Invalid("retention plan context is outside the supported clock range"))
}

pub(super) fn writer_protection(
    transaction: &Transaction<'_>,
    database: &Path,
) -> Result<RetentionProtectionSnapshot> {
    let history_identity = crate::read_history_identity(transaction)?;
    let (saved_anchors, pins) = crate::cleanup_preview::load_writer_protection(
        database,
        &history_identity,
    )
    .map_err(|_| {
        StoreError::Invalid("saved-task or pinned-evidence protection could not be verified")
    })?;
    let pending_sessions = load_writer_pending_sessions(transaction)?;
    Ok(RetentionProtectionSnapshot {
        saved_anchors,
        pending_sessions,
        pins,
        verified: true,
    })
}

fn apply_batch(
    transaction: &Transaction<'_>,
    job: &mut RetentionMaintenanceJob,
    now_unix_ns: u64,
    database: &Path,
) -> Result<RetentionMaintenanceStep> {
    let cutoff = i64::try_from(job.cutoff_unix_ns)
        .map_err(|_| StoreError::Invalid("retention maintenance cutoff exceeds SQLite INTEGER"))?;
    let cursor = job.cursor.clone().map(|cursor| retention::RetentionCursor {
        source_id: cursor.source_id,
        event_id: cursor.event_id,
        revision: cursor.revision,
    });
    let plan_context = writer_plan_context(transaction, job.cutoff_unix_ns, now_unix_ns)?;
    let facts: RetentionFactSnapshot = read_retention_fact_snapshot(transaction)?;
    let protection = writer_protection(transaction, database)?;
    let batch = retention::prune_bounded_classified_in(
        transaction,
        &plan_context,
        &facts,
        &protection,
        cursor,
        retention::MAX_RETENTION_BATCH_RECORDS,
    )?;
    let removed = batch.removed_observations;
    let applied_state = retention::read_state(transaction)?;
    job.cursor = batch.cursor.map(|cursor| RetentionMaintenanceCursor {
        source_id: cursor.source_id,
        event_id: cursor.event_id,
        revision: cursor.revision,
    });
    if batch.exhausted {
        if job.cutoff_unix_ns < applied_state.cutoff_unix_ns.max(0) as u64 {
            return Err(StoreError::Invalid("retention cutoff cannot decrease"));
        }
        // Native-attention metadata is keyed to the full receipt cutoff, not
        // to a single observation batch. Scrub it only in the final path where
        // the full cutoff and final visibility barrier commit atomically, so
        // an active or cancelled first batch cannot clear later-batch metadata.
        crate::native_attention::prune_before(transaction, cutoff)?;
        let barrier = retention::advance_retention_state(transaction, Some(job.cutoff_unix_ns))?;
        job.batches_committed = job
            .batches_committed
            .checked_add(1)
            .ok_or(StoreError::Invalid(
                "retention maintenance batch count is exhausted",
            ))?;
        job.removed_observations =
            job.removed_observations
                .checked_add(removed as u64)
                .ok_or(StoreError::Invalid(
                    "retention maintenance removed count is exhausted",
                ))?;
        job.snapshot_barrier = barrier.watermark();
        job.state = RetentionMaintenanceState::Completed;
        write_job(transaction, job)?;
        let status = current_status(transaction, Some(job))?;
        Ok(RetentionMaintenanceStep {
            cutoff_unix_ns: Some(job.cutoff_unix_ns),
            removed_observations: removed,
            committed: true,
            processed_batch: true,
            completed: true,
            cancelled: false,
            minimum_snapshot_id: barrier,
            status,
        })
    } else {
        // Protected or deferred candidates consume cursor progress without
        // deletion; the caller commits a visibility barrier for this batch.
        let barrier = retention::advance_retention_state(transaction, None)?;
        job.batches_committed = job
            .batches_committed
            .checked_add(1)
            .ok_or(StoreError::Invalid(
                "retention maintenance batch count is exhausted",
            ))?;
        job.removed_observations =
            job.removed_observations
                .checked_add(removed as u64)
                .ok_or(StoreError::Invalid(
                    "retention maintenance removed count is exhausted",
                ))?;
        job.snapshot_barrier = barrier.watermark();
        job.state = RetentionMaintenanceState::Active;
        write_job(transaction, job)?;
        let status = current_status(transaction, Some(job))?;
        Ok(RetentionMaintenanceStep {
            cutoff_unix_ns: Some(job.cutoff_unix_ns),
            removed_observations: removed,
            committed: true,
            processed_batch: true,
            completed: false,
            cancelled: false,
            minimum_snapshot_id: barrier,
            status,
        })
    }
}

fn process_opportunity(
    transaction: &Transaction<'_>,
    now_unix_ns: u64,
    database: &Path,
) -> Result<Applied> {
    match classify_opportunity(transaction, now_unix_ns)? {
        Opportunity::Idle => {
            let job = read_job(transaction)?;
            Ok(Applied::NoWrite(no_write_step(
                transaction,
                job.as_ref(),
                false,
                false,
            )?))
        }
        Opportunity::Cancelled => {
            let job = read_job(transaction)?;
            Ok(Applied::NoWrite(no_write_step(
                transaction,
                job.as_ref(),
                true,
                false,
            )?))
        }
        Opportunity::Completed => {
            let job = read_job(transaction)?;
            Ok(Applied::NoWrite(no_write_step(
                transaction,
                job.as_ref(),
                false,
                true,
            )?))
        }
        Opportunity::CompleteAlready => {
            let mut job = read_job(transaction)?
                .ok_or(StoreError::Invalid("retention maintenance job is missing"))?;
            let state = retention::read_state(transaction)?;
            job.state = RetentionMaintenanceState::Completed;
            job.snapshot_barrier = state.minimum_snapshot_id.max(0) as u64;
            write_job(transaction, &job)?;
            let status = current_status(transaction, Some(&job))?;
            Ok(Applied::Write(RetentionMaintenanceStep {
                cutoff_unix_ns: Some(job.cutoff_unix_ns),
                removed_observations: 0,
                committed: true,
                processed_batch: false,
                completed: true,
                cancelled: false,
                minimum_snapshot_id: current_minimum_snapshot(transaction)?,
                status,
            }))
        }
        Opportunity::Active => {
            let mut job = read_job(transaction)?
                .ok_or(StoreError::Invalid("retention maintenance job is missing"))?;
            let step = apply_batch(transaction, &mut job, now_unix_ns, database)?;
            Ok(Applied::Write(step))
        }
        Opportunity::Start { cutoff_unix_ns } => {
            let state = retention::read_state(transaction)?;
            if cutoff_unix_ns <= state.cutoff_unix_ns.max(0) as u64 {
                return Ok(Applied::NoWrite(no_write_step(
                    transaction,
                    None,
                    false,
                    false,
                )?));
            }
            let mut job = RetentionMaintenanceJob {
                version: JOB_VERSION,
                state: RetentionMaintenanceState::Active,
                cutoff_unix_ns,
                cursor: None,
                batches_committed: 0,
                removed_observations: 0,
                snapshot_barrier: state.minimum_snapshot_id.max(0) as u64,
            };
            let step = apply_batch(transaction, &mut job, now_unix_ns, database)?;
            Ok(Applied::Write(step))
        }
    }
}

impl Store {
    /// Existing persisted retention job, if one has been scheduled.
    pub fn retention_maintenance_status(&self) -> Result<Option<RetentionMaintenanceStatus>> {
        let transaction = self.connection.unchecked_transaction()?;
        let job = read_job(&transaction)?;
        let Some(job) = job else {
            return Ok(None);
        };
        let incarnation = retention::read_incarnation(&transaction)?;
        Ok(Some(status_from_job(&job, incarnation)))
    }

    /// Executes at most one bounded retention batch for one scheduling opportunity.
    pub fn advance_retention_maintenance(
        &mut self,
        now_unix_ns: u64,
    ) -> Result<RetentionMaintenanceStep> {
        if now_unix_ns > i64::MAX as u64 {
            return Err(StoreError::Invalid("retention clock exceeds SQLite time"));
        }
        if self.connection.is_readonly(rusqlite::MAIN_DB)? {
            return Err(StoreError::Invalid(
                "retention maintenance requires a writable store",
            ));
        }
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::WriterLease(std::io::Error::other(
                "retention maintenance requires a writer lease",
            )));
        }
        self.verify_write_admission()?;

        // Classify under a read transaction first so idle ticks do not take
        // the writer lock away from pending ingestion.
        let opportunity = {
            let transaction = self.connection.unchecked_transaction()?;
            let opportunity = classify_opportunity(&transaction, now_unix_ns)?;
            transaction.commit()?;
            opportunity
        };
        match opportunity {
            Opportunity::Idle => {
                return no_write_step(&self.connection, None, false, false);
            }
            Opportunity::Cancelled => {
                let job = read_job(&self.connection)?;
                return no_write_step(&self.connection, job.as_ref(), true, false);
            }
            Opportunity::Completed => {
                let job = read_job(&self.connection)?;
                return no_write_step(&self.connection, job.as_ref(), false, true);
            }
            Opportunity::Active | Opportunity::Start { .. } | Opportunity::CompleteAlready => {}
        }

        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let database = self
            .writer_lease
            .as_ref()
            .map(|lease| lease.database_path().to_path_buf())
            .ok_or_else(|| {
                StoreError::WriterLease(std::io::Error::other(
                    "retention maintenance requires a writer lease",
                ))
            })?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let database = std::path::PathBuf::new();
        let applied = process_opportunity(&transaction, now_unix_ns, &database)?;
        match applied {
            Applied::NoWrite(step) => {
                drop(transaction);
                Ok(step)
            }
            Applied::Write(step) => {
                #[cfg(test)]
                test_faults::before_commit()?;
                transaction.commit()?;
                #[cfg(test)]
                test_faults::after_commit()?;
                Ok(step)
            }
        }
    }

    /// Clock wrapper used by the collector's writer tick.
    pub fn advance_current_retention_maintenance(&mut self) -> Result<RetentionMaintenanceStep> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StoreError::Invalid("retention clock precedes the Unix epoch"))?;
        let nanos = u64::try_from(now.as_nanos())
            .map_err(|_| StoreError::Invalid("retention clock is outside the supported range"))?;
        self.advance_retention_maintenance(nanos)
    }

    /// Requests cancellation at the next batch boundary without moving state.
    pub fn cancel_retention_maintenance(&mut self) -> Result<bool> {
        if self.connection.is_readonly(rusqlite::MAIN_DB)? {
            return Err(StoreError::Invalid(
                "retention maintenance requires a writable store",
            ));
        }
        #[cfg(target_os = "linux")]
        if self.writer_lease.is_none() {
            return Err(StoreError::WriterLease(std::io::Error::other(
                "retention maintenance requires a writer lease",
            )));
        }
        self.verify_write_admission()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut job) = read_job(&transaction)? else {
            return Ok(false);
        };
        if job.state != RetentionMaintenanceState::Active {
            return Ok(false);
        }
        job.state = RetentionMaintenanceState::Cancelled;
        write_job(&transaction, &job)?;
        transaction.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod test_faults {
    use crate::{Result, StoreError};
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub(super) enum FaultPoint {
        #[default]
        None,
        BeforeCommit,
        AfterCommit,
    }

    thread_local! {
        static POINT: Cell<FaultPoint> = const { Cell::new(FaultPoint::None) };
    }

    pub(super) struct FaultGuard;

    impl Drop for FaultGuard {
        fn drop(&mut self) {
            POINT.with(|point| point.set(FaultPoint::None));
        }
    }

    pub(super) fn install(point: FaultPoint) -> FaultGuard {
        POINT.with(|current| current.set(point));
        FaultGuard
    }

    fn current() -> FaultPoint {
        POINT.with(|point| point.get())
    }

    pub(super) fn before_commit() -> Result<()> {
        if current() == FaultPoint::BeforeCommit {
            Err(StoreError::InjectedFailure)
        } else {
            Ok(())
        }
    }

    pub(super) fn after_commit() -> Result<()> {
        if current() == FaultPoint::AfterCommit {
            Err(StoreError::InjectedFailure)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_attention::{
        NativeAttentionCapture, NativeAttentionKind, NativeAttentionScope,
    };
    use crate::{
        AutomaticRetentionPolicy, CommitOutcome, ObservationBatch, ObservationIdentity,
        ObservationKind, ObservationQuery, StoredObservation, StoredScope,
    };
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SOURCE: &str = "harness.fixture";
    const POLICY_AGE: u64 = 40_000;
    const POLICY_NOW: u64 = 140_000;
    const TARGET_CUTOFF: u64 = POLICY_NOW - POLICY_AGE;

    static UNIQUE: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "agenturm-v2-b05-{tag}-{}-{}",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn db(&self) -> PathBuf {
            self.0.join("history.sqlite")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn observation(event_id: &str, session_id: &str, timestamp: u64) -> StoredObservation {
        StoredObservation {
            event_id: event_id.into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some(session_id.into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::SessionStarted,
        }
    }

    fn eligible_observation(index: usize) -> StoredObservation {
        observation(
            &format!("old-{index:04}"),
            &format!("session-{}", index % 5),
            10 + index as u64,
        )
    }

    fn seed_observations(
        store: &mut Store,
        count: usize,
        mut make: impl FnMut(usize) -> StoredObservation,
    ) -> String {
        let mut cursor: Option<String> = None;
        let mut start = 0;
        let mut step = 0;
        while start < count {
            let end = (start + 400).min(count);
            let observations = (start..end).map(&mut make).collect();
            step += 1;
            let next_cursor = format!("ingest-{step}");
            let batch = ObservationBatch::new_deterministic(
                SOURCE,
                cursor.clone(),
                next_cursor.clone(),
                observations,
            )
            .unwrap();
            assert_eq!(
                store.commit_batch(&batch).unwrap(),
                CommitOutcome::Committed {
                    inserted: end - start
                }
            );
            cursor = Some(next_cursor);
            start = end;
        }
        cursor.unwrap_or_default()
    }

    fn seed_eligible_rows(store: &mut Store, count: usize) -> String {
        seed_observations(store, count, eligible_observation)
    }

    fn install_empty_protection_schema(db: &std::path::Path, store: &Store) {
        // Initialize the recognized workspace-ledger envelope and saved-task
        // tables before adding a valid empty E07 protection schema.
        let workspace = crate::WorkspaceLedger::open(db).unwrap();
        let task = workspace
            .create_task(None, "Synthetic fixture initialization", "fixture only")
            .unwrap();
        assert!(workspace.delete_task(task.id).unwrap());
        drop(workspace);
        let identity = store.history_identity().unwrap();
        let sidecar = std::path::PathBuf::from(format!("{}.workspace.sqlite", db.display()));
        let connection = Connection::open(sidecar).unwrap();
        connection.execute_batch(
            "CREATE TABLE agenturm_e07_protection_meta (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                schema_version INTEGER NOT NULL CHECK (schema_version = 1)
             );
             CREATE TABLE agenturm_e07_evidence_pins (
                pin_id INTEGER PRIMARY KEY AUTOINCREMENT,
                history_identity TEXT NOT NULL CHECK (typeof(history_identity) = 'text' AND length(history_identity) = 32),
                source_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                worker_key TEXT NOT NULL,
                turn_key TEXT NOT NULL,
                event_id TEXT NOT NULL,
                revision INTEGER NOT NULL CHECK (revision >= 0 AND revision <= 4294967295),
                history_sequence INTEGER NOT NULL CHECK (history_sequence > 0),
                event_digest BLOB NOT NULL CHECK (typeof(event_digest) = 'blob' AND length(event_digest) = 32),
                created_at_unix_ns INTEGER NOT NULL CHECK (created_at_unix_ns > 0),
                UNIQUE(history_identity, source_id, session_id, worker_key, turn_key, event_id, revision)
             );
             CREATE INDEX agenturm_e07_evidence_pins_by_scope
                ON agenturm_e07_evidence_pins(history_identity, source_id, session_id, worker_key, turn_key);",
        ).unwrap();
        connection
            .execute(
                "INSERT INTO agenturm_e07_protection_meta VALUES (1, ?1, 1)",
                [identity],
            )
            .unwrap();
    }

    fn seed_native_attention_fixture(store: &mut Store) -> [String; 3] {
        let identity = store.history_identity().unwrap();
        let binding = match store.read_incarnation().unwrap() {
            Some(incarnation) => format!("{identity}:{incarnation}"),
            None => identity,
        };
        seed_observations(store, 1201, |index| {
            let mut row = eligible_observation(index);
            row.identity.turn_id = Some(format!("turn-{index:04}"));
            row
        });
        let collector = agenturm_kernel::ExtensionId::parse("otlp.attention").unwrap();
        let anchors = [0usize, 600, 1100];
        let mut ids = Vec::with_capacity(anchors.len());
        for (slot, index) in anchors.into_iter().enumerate() {
            let capture = NativeAttentionCapture {
                history_binding: binding.clone(),
                scope: NativeAttentionScope {
                    source_id: SOURCE.into(),
                    session_id: format!("session-{}", index % 5),
                    turn_id: format!("turn-{index:04}"),
                    worker_id: None,
                },
                sender_id: format!("{:032x}", slot + 1),
                event_id: format!("attention-{slot}"),
                sequence: 1,
                kind: NativeAttentionKind::TurnStarted,
                request_id: None,
                source_time_unix_ns: Some(10 + slot as u64),
            };
            let receipt = store
                .admit_native_attention(&collector, &capture, None)
                .unwrap();
            assert!(!receipt.replayed);
            store
                .connection
                .execute(
                    "UPDATE agenturm_native_attention_events
                     SET receipt_time_unix_ns=?1, source_time_unix_ns=?2
                     WHERE event_id=?3",
                    params![60 + slot as i64, 10 + slot as i64, receipt.event_id],
                )
                .unwrap();
            ids.push(receipt.event_id);
        }
        ids.try_into().ok().unwrap()
    }

    type AttentionMetadata = (
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );

    fn native_attention_metadata(store: &Store, event_id: &str) -> AttentionMetadata {
        store
            .connection
            .query_row(
                "SELECT receipt_time_unix_ns, source_time_unix_ns, source_id,
                        session_id, turn_id, worker_id
                 FROM agenturm_native_attention_events WHERE event_id=?1",
                [event_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap()
    }

    fn retention_state(store: &Store) -> (i64, i64, i64) {
        store
            .connection
            .query_row(
                "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
                 FROM agenturm_retention_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }

    fn enable_age_policy(store: &mut Store) {
        store
            .set_automatic_retention(AutomaticRetentionPolicy {
                max_age_ns: Some(POLICY_AGE),
            })
            .unwrap();
    }

    fn observation_count(store: &Store) -> usize {
        store
            .connection
            .query_row("SELECT COUNT(*) FROM agenturm_observations", [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn retired_count(store: &Store) -> usize {
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM agenturm_retired_observations",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn event_exists(store: &Store, table: &str, event_id: &str) -> bool {
        store
            .connection
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE event_id=?1)"),
                [event_id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    }

    #[derive(Debug, Eq, PartialEq)]
    struct Fingerprint {
        observations: Vec<(String, StoredObservation)>,
        retired: Vec<(String, String, i64, String)>,
        cursor: Option<String>,
        summaries: Vec<(String, String, i64, i64, i64)>,
        retention: (i64, i64, i64),
        receipts: i64,
        batches: i64,
        maintenance: Option<RetentionMaintenanceStatus>,
    }

    fn fingerprint(store: &Store) -> Fingerprint {
        let mut retired_statement = store
            .connection
            .prepare(
                "SELECT source_id, event_id, revision, event_digest
                 FROM agenturm_retired_observations
                 ORDER BY source_id, event_id, revision",
            )
            .unwrap();
        let retired = retired_statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let mut summary_statement = store
            .connection
            .prepare(
                "SELECT source_id, session_id, last_activity_unix_ns, observation_count,
                        latest_sequence
                 FROM agenturm_session_summaries ORDER BY source_id, session_id",
            )
            .unwrap();
        let summaries = summary_statement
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
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let retention = store
            .connection
            .query_row(
                "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
                 FROM agenturm_retention_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let receipts = store
            .connection
            .query_row("SELECT COUNT(*) FROM agenturm_ingest_receipts", [], |row| {
                row.get(0)
            })
            .unwrap();
        let batches = store
            .connection
            .query_row("SELECT COUNT(*) FROM agenturm_history_batches", [], |row| {
                row.get(0)
            })
            .unwrap();
        Fingerprint {
            observations: store.observations().unwrap(),
            retired,
            cursor: store.source_cursor(SOURCE).unwrap(),
            summaries,
            retention,
            receipts,
            batches,
            maintenance: store.retention_maintenance_status().unwrap(),
        }
    }

    #[test]
    fn v2_b05_bounded() {
        let scratch = Scratch::new("bounded");
        let db = scratch.db();
        let mut store = Store::open_collector(&db).unwrap();
        seed_eligible_rows(&mut store, 1201);
        install_empty_protection_schema(&db, &store);
        let reader = Store::open_read_only(&db).unwrap();
        let initial_version = reader.data_version().unwrap();

        // Negative control: no explicit managed policy or unmarked legacy
        // policy schedules no deletion and takes no writer transaction.
        let idle = store.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(!idle.processed_batch);
        assert_eq!(idle.removed_observations, 0);
        assert!(idle.status.is_none());
        assert_eq!(observation_count(&store), 1201);
        assert_eq!(reader.data_version().unwrap(), initial_version);
        store
            .connection
            .execute(
                "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)",
                [
                    POLICY_KEY,
                    &serde_json::to_string(&AutomaticRetentionPolicy {
                        max_age_ns: Some(POLICY_AGE),
                    })
                    .unwrap(),
                ],
            )
            .unwrap();
        let legacy_version = reader.data_version().unwrap();
        let legacy = store.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(!legacy.processed_batch);
        assert_eq!(observation_count(&store), 1201);
        assert_eq!(reader.data_version().unwrap(), legacy_version);

        enable_age_policy(&mut store);
        let mut observed_version = reader.data_version().unwrap();
        let mut steps = Vec::new();
        for _ in 0..10 {
            let step = store.advance_retention_maintenance(POLICY_NOW).unwrap();
            assert!(
                step.processed_batch,
                "expected batch before completion: {step:?}"
            );
            assert!(step.committed);
            assert!(step.removed_observations <= MAX_MAINTENANCE_BATCH_RECORDS);
            let version = reader.data_version().unwrap();
            assert_ne!(
                version, observed_version,
                "each maintenance batch must commit its own transaction"
            );
            observed_version = version;
            steps.push(step);
            if steps.last().unwrap().completed {
                break;
            }
        }
        assert!(
            steps.len() >= 3,
            "1201 rows must be processed in at least three commits: {}",
            steps.len()
        );
        assert_eq!(
            steps
                .iter()
                .map(|step| step.removed_observations)
                .sum::<usize>(),
            1201
        );
        assert_eq!(steps.last().unwrap().removed_observations, 201);
        assert!(
            steps[..steps.len() - 1]
                .iter()
                .all(|step| step.removed_observations == 500)
        );
        assert!(steps.last().unwrap().completed);
        assert_eq!(observation_count(&store), 0);
        assert_eq!(retired_count(&store), 1201);
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            TARGET_CUTOFF
        );
        let status = store.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(status.state, RetentionMaintenanceState::Completed);
        assert_eq!(status.removed_observations, 1201);
        assert_eq!(status.batches_committed, steps.len() as u64);

        // Positive old-entrypoint control: the explicit prune removes all 1201
        // rows in one atomic call, so the bounded path differs deliberately.
        let control_scratch = Scratch::new("bounded-control");
        let mut control = Store::open_collector(control_scratch.db()).unwrap();
        seed_eligible_rows(&mut control, 1201);
        let outcome = control.prune_observations_before(TARGET_CUTOFF).unwrap();
        assert_eq!(outcome.removed_observations, 1201);
        assert!(outcome.removed_observations > MAX_MAINTENANCE_BATCH_RECORDS);
    }

    #[test]
    fn v2_b05_restart() {
        let control_scratch = Scratch::new("restart-control");
        let mut control = Store::open_collector(control_scratch.db()).unwrap();
        seed_eligible_rows(&mut control, 1201);
        enable_age_policy(&mut control);
        install_empty_protection_schema(control_scratch.db().as_path(), &control);
        let mut control_steps = 0;
        loop {
            let step = control.advance_retention_maintenance(POLICY_NOW).unwrap();
            control_steps += 1;
            if step.completed {
                break;
            }
            assert!(control_steps < 10);
        }
        assert_eq!(control_steps, 3);
        let control_fp = fingerprint(&control);

        let scratch = Scratch::new("restart");
        let db = scratch.db();
        let mut store = Store::open_collector(&db).unwrap();
        seed_eligible_rows(&mut store, 1201);
        enable_age_policy(&mut store);
        install_empty_protection_schema(&db, &store);
        let first = store.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(first.processed_batch && !first.completed);
        assert_eq!(first.removed_observations, 500);
        let checkpoint_status = store.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(checkpoint_status.state, RetentionMaintenanceState::Active);
        assert_eq!(checkpoint_status.removed_observations, 500);
        assert!(checkpoint_status.cursor.is_some());
        let before_crash = fingerprint(&store);

        // Injected crash before the next batch commits rolls back all staged
        // progress and keeps the committed cursor/barrier intact.
        {
            let _fault = test_faults::install(test_faults::FaultPoint::BeforeCommit);
            let error = store.advance_retention_maintenance(POLICY_NOW).unwrap_err();
            assert!(matches!(error, StoreError::InjectedFailure));
        }
        assert_eq!(fingerprint(&store), before_crash);
        assert_eq!(observation_count(&store), 701);
        assert_eq!(retired_count(&store), 500);
        drop(store);

        // Reopen resumes from the persisted cursor. Simulate a crash after the
        // second batch committed but before the caller saw the result.
        let mut reopened = Store::open_collector(&db).unwrap();
        let before_post_commit = fingerprint(&reopened);
        {
            let _fault = test_faults::install(test_faults::FaultPoint::AfterCommit);
            let error = reopened
                .advance_retention_maintenance(POLICY_NOW)
                .unwrap_err();
            assert!(matches!(error, StoreError::InjectedFailure));
        }
        let after_post_commit = fingerprint(&reopened);
        assert_ne!(after_post_commit, before_post_commit);
        let after_status = reopened.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(after_status.state, RetentionMaintenanceState::Active);
        assert_eq!(after_status.removed_observations, 1000);
        assert_eq!(after_status.batches_committed, 2);
        assert_eq!(observation_count(&reopened), 201);
        assert_eq!(retired_count(&reopened), 1000);

        let resumed = reopened.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(resumed.processed_batch && resumed.completed);
        assert_eq!(resumed.removed_observations, 201);
        assert_eq!(fingerprint(&reopened), control_fp);
        assert_eq!(retired_count(&reopened), 1201);
    }

    #[test]
    fn v2_b05_ingest() {
        let scratch = Scratch::new("ingest");
        let db = scratch.db();
        let mut writer = Store::open_collector(&db).unwrap();
        let seed_cursor = seed_eligible_rows(&mut writer, 1001);
        enable_age_policy(&mut writer);
        install_empty_protection_schema(&db, &writer);
        let first = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(first.processed_batch && !first.completed);
        assert_eq!(first.removed_observations, 500);
        let paused_status = writer.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(paused_status.removed_observations, 500);
        assert_eq!(paused_status.batches_committed, 1);

        // A second connection shares the process writer lease. Its pending
        // ingestion commits while the job is paused between batches, before
        // the next maintenance opportunity runs.
        let mut pending = Store::open_collector(&db).unwrap();
        assert_eq!(
            pending.source_cursor(SOURCE).unwrap().as_deref(),
            Some(seed_cursor.as_str())
        );
        let pending_batch = ObservationBatch::new_deterministic(
            SOURCE,
            Some(seed_cursor),
            "pending-cursor",
            vec![observation(
                "pending-recent",
                "session-0",
                TARGET_CUTOFF + 5,
            )],
        )
        .unwrap();
        assert_eq!(
            pending.commit_batch(&pending_batch).unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );
        assert_eq!(
            pending.source_cursor(SOURCE).unwrap().as_deref(),
            Some("pending-cursor")
        );
        assert!(event_exists(
            &writer,
            "agenturm_observations",
            "pending-recent"
        ));
        assert_eq!(
            writer.retention_maintenance_status().unwrap().unwrap(),
            paused_status
        );

        let second = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(second.processed_batch && !second.completed);
        assert_eq!(second.removed_observations, 500);
        assert!(event_exists(
            &writer,
            "agenturm_observations",
            "pending-recent"
        ));
        let third = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(third.processed_batch && third.completed);
        assert_eq!(third.removed_observations, 1);
        assert_eq!(observation_count(&writer), 1);
        assert_eq!(retired_count(&writer), 1001);
        assert!(event_exists(
            &writer,
            "agenturm_observations",
            "pending-recent"
        ));
        assert_eq!(
            writer.source_cursor(SOURCE).unwrap().as_deref(),
            Some("pending-cursor")
        );
    }

    #[test]
    fn v2_b05_race() {
        let scratch = Scratch::new("race");
        let db = scratch.db();
        let mut writer = Store::open_collector(&db).unwrap();
        let seed_cursor = seed_eligible_rows(&mut writer, 701);
        enable_age_policy(&mut writer);
        install_empty_protection_schema(&db, &writer);
        let mut racer = Store::open_collector(&db).unwrap();

        let first = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(first.processed_batch && !first.completed);
        assert_eq!(first.removed_observations, 500);
        assert_eq!(
            writer.automatic_retention_status().unwrap().cutoff_unix_ns,
            0,
            "the full cutoff must not advance ahead of the remaining batches"
        );
        assert!(!event_exists(&writer, "agenturm_observations", "old-0000"));
        assert!(event_exists(
            &writer,
            "agenturm_retired_observations",
            "old-0000"
        ));

        // The second connection replays the retired event under a fresh
        // request while the applied cutoff is still zero. Retired-row identity
        // prevents resurrection; the same digest is a no-op.
        let resurrect_same = ObservationBatch {
            request_id: "race-same".into(),
            source_id: SOURCE.into(),
            expected_cursor: Some(seed_cursor.clone()),
            next_cursor: "race-cursor-1".into(),
            observations: vec![eligible_observation(0)],
        };
        assert_eq!(
            racer.commit_batch(&resurrect_same).unwrap(),
            CommitOutcome::Committed { inserted: 0 }
        );
        assert_eq!(
            racer.source_cursor(SOURCE).unwrap().as_deref(),
            Some("race-cursor-1")
        );
        assert!(!event_exists(&racer, "agenturm_observations", "old-0000"));
        assert!(event_exists(
            &racer,
            "agenturm_retired_observations",
            "old-0000"
        ));

        let mut conflicting = eligible_observation(0);
        conflicting.observed_at_unix_ns = 11;
        let resurrect_conflict = ObservationBatch {
            request_id: "race-conflict".into(),
            source_id: SOURCE.into(),
            expected_cursor: Some("race-cursor-1".into()),
            next_cursor: "race-cursor-2".into(),
            observations: vec![conflicting],
        };
        assert!(matches!(
            racer.commit_batch(&resurrect_conflict),
            Err(StoreError::EventConflict { event_id }) if event_id == "old-0000"
        ));
        assert_eq!(
            racer.source_cursor(SOURCE).unwrap().as_deref(),
            Some("race-cursor-1")
        );
        assert!(!event_exists(&racer, "agenturm_observations", "old-0000"));
        assert_eq!(retired_count(&racer), 500);

        // Positive control: the second connection can still commit a fresh
        // event while the job is active; only retired rows are protected.
        let fresh = ObservationBatch::new_deterministic(
            SOURCE,
            Some("race-cursor-1".to_owned()),
            "race-cursor-2",
            vec![observation(
                "fresh-race",
                "session-fresh",
                TARGET_CUTOFF + 7,
            )],
        )
        .unwrap();
        assert_eq!(
            racer.commit_batch(&fresh).unwrap(),
            CommitOutcome::Committed { inserted: 1 }
        );
        assert!(event_exists(&racer, "agenturm_observations", "fresh-race"));
        assert!(!event_exists(&racer, "agenturm_observations", "old-0000"));
        assert_eq!(retired_count(&racer), 500);

        let finish = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(finish.processed_batch && finish.completed);
        assert_eq!(finish.removed_observations, 201);
        assert_eq!(retired_count(&writer), 701);
        assert_eq!(observation_count(&writer), 1);
        assert!(event_exists(&writer, "agenturm_observations", "fresh-race"));
        assert!(!event_exists(&writer, "agenturm_observations", "old-0000"));
        assert!(event_exists(
            &writer,
            "agenturm_retired_observations",
            "old-0000"
        ));
        assert_eq!(
            writer.automatic_retention_status().unwrap().cutoff_unix_ns,
            TARGET_CUTOFF
        );
    }

    #[test]
    fn v2_b05_cancel() {
        let scratch = Scratch::new("cancel");
        let db = scratch.db();
        let mut writer = Store::open_collector(&db).unwrap();
        seed_eligible_rows(&mut writer, 1201);
        enable_age_policy(&mut writer);
        install_empty_protection_schema(&db, &writer);
        let old_snapshot = writer.observation_page(1).unwrap().snapshot_id;

        let first = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(first.processed_batch && !first.completed);
        assert_eq!(first.removed_observations, 500);
        let active = writer.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(active.state, RetentionMaintenanceState::Active);
        assert_eq!(active.removed_observations, 500);
        assert_eq!(active.batches_committed, 1);
        let cursor = active.cursor.clone();
        assert!(cursor.is_some());
        let barrier = active.snapshot_barrier;
        assert_eq!(
            writer.automatic_retention_status().unwrap().cutoff_unix_ns,
            0,
            "the full cutoff must remain old until the job completes"
        );

        let reader = Store::open_read_only(&db).unwrap();
        let before_cancel = reader.observation_page(1).unwrap();
        assert_eq!(before_cancel.snapshot_id, barrier);
        assert_eq!(observation_count(&writer), 701);
        assert_eq!(retired_count(&writer), 500);
        let old_query = ObservationQuery {
            snapshot_id: Some(old_snapshot),
            ..ObservationQuery::latest(1)
        };
        assert!(matches!(
            reader.query_observations(&old_query),
            Err(StoreError::ExpiredHistorySnapshot { minimum_snapshot_id })
                if minimum_snapshot_id == barrier
        ));

        // Cancellation comes from a second connection and is durable at the
        // batch boundary without touching progress or visibility state.
        let mut canceller = Store::open_collector(&db).unwrap();
        assert!(canceller.cancel_retention_maintenance().unwrap());
        assert!(!canceller.cancel_retention_maintenance().unwrap());
        let cancelled = writer.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(cancelled.state, RetentionMaintenanceState::Cancelled);
        assert_eq!(cancelled.cursor, cursor);
        assert_eq!(cancelled.batches_committed, 1);
        assert_eq!(cancelled.removed_observations, 500);
        assert_eq!(cancelled.snapshot_barrier, barrier);
        assert_eq!(cancelled.cutoff_unix_ns, TARGET_CUTOFF);
        assert_eq!(
            writer.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
        let retention_state_before: (i64, i64, i64) = writer
            .connection
            .query_row(
                "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
                 FROM agenturm_retention_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();

        let stepped = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(stepped.cancelled && !stepped.processed_batch && !stepped.committed);
        assert_eq!(stepped.removed_observations, 0);
        assert_eq!(stepped.cutoff_unix_ns, Some(TARGET_CUTOFF));
        assert_eq!(
            stepped.status.as_ref().unwrap().cursor,
            cursor,
            "cancel at a boundary preserves the committed cursor"
        );
        assert_eq!(stepped.status.as_ref().unwrap().snapshot_barrier, barrier);
        assert_eq!(stepped.minimum_snapshot_id, barrier);
        let retention_state_after: (i64, i64, i64) = writer
            .connection
            .query_row(
                "SELECT cutoff_unix_ns, snapshot_offset, minimum_snapshot_id
                 FROM agenturm_retention_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(retention_state_after, retention_state_before);
        assert_eq!(observation_count(&writer), 701);
        assert_eq!(retired_count(&writer), 500);
        let after_cancel = reader.observation_page(1).unwrap();
        assert_eq!(after_cancel, before_cancel);
        assert!(matches!(
            reader.query_observations(&old_query),
            Err(StoreError::ExpiredHistorySnapshot { minimum_snapshot_id })
                if minimum_snapshot_id == barrier
        ));

        // A cancelled target is not silently restarted by the next tick.
        let again = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(again.cancelled && !again.processed_batch && !again.committed);
        assert_eq!(
            again.status.as_ref().unwrap().state,
            RetentionMaintenanceState::Cancelled
        );
        assert_eq!(observation_count(&writer), 701);
    }

    #[test]
    fn v2_b05_native_attention() {
        let scratch = Scratch::new("native-attention-cancel");
        let db = scratch.db();
        let mut writer = Store::open_collector(&db).unwrap();
        let ids = seed_native_attention_fixture(&mut writer);
        let before_metadata = ids
            .iter()
            .map(|event_id| native_attention_metadata(&writer, event_id))
            .collect::<Vec<_>>();
        assert!(
            before_metadata
                .iter()
                .all(|metadata| metadata.0.is_some() && metadata.2.is_some())
        );
        enable_age_policy(&mut writer);
        install_empty_protection_schema(&db, &writer);

        let first = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(first.processed_batch && !first.completed);
        assert_eq!(first.removed_observations, 500);
        let active = writer.retention_maintenance_status().unwrap().unwrap();
        let cursor = active.cursor.clone();
        assert!(cursor.is_some());
        let barrier = active.snapshot_barrier;
        assert!(!event_exists(&writer, "agenturm_observations", "old-0000"));
        assert!(event_exists(&writer, "agenturm_observations", "old-0600"));
        assert!(event_exists(&writer, "agenturm_observations", "old-1100"));
        assert_eq!(
            native_attention_metadata(&writer, &ids[1]),
            before_metadata[1],
            "old native-attention metadata for a later batch must remain untouched"
        );
        assert_eq!(
            native_attention_metadata(&writer, &ids[2]),
            before_metadata[2],
            "old native-attention metadata for the final batch must remain untouched"
        );

        let reader = Store::open_read_only(&db).unwrap();
        let page_before_cancel = reader.observation_page(1).unwrap();
        assert_eq!(page_before_cancel.snapshot_id, barrier);
        let state_before_cancel = retention_state(&writer);
        let mut canceller = Store::open_collector(&db).unwrap();
        assert!(canceller.cancel_retention_maintenance().unwrap());
        let cancelled = writer.retention_maintenance_status().unwrap().unwrap();
        assert_eq!(cancelled.state, RetentionMaintenanceState::Cancelled);
        assert_eq!(cancelled.cursor, cursor);
        assert_eq!(cancelled.snapshot_barrier, barrier);

        let stepped = writer.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(stepped.cancelled && !stepped.processed_batch && !stepped.committed);
        assert_eq!(stepped.removed_observations, 0);
        assert_eq!(stepped.status.as_ref().unwrap().cursor, cursor);
        assert_eq!(stepped.status.as_ref().unwrap().snapshot_barrier, barrier);
        assert_eq!(stepped.minimum_snapshot_id, barrier);
        assert_eq!(retention_state(&writer), state_before_cancel);
        assert_eq!(reader.observation_page(1).unwrap(), page_before_cancel);
        assert_eq!(observation_count(&writer), 701);
        assert_eq!(retired_count(&writer), 500);
        assert_eq!(
            native_attention_metadata(&writer, &ids[1]),
            before_metadata[1],
            "cancel at the first boundary must preserve later native-attention metadata"
        );
        assert_eq!(
            native_attention_metadata(&writer, &ids[2]),
            before_metadata[2],
            "cancel at the first boundary must preserve final-batch metadata"
        );

        // Positive completion control: all old native-attention metadata is
        // cleaned atomically with the final cutoff/visibility barrier.
        let control_scratch = Scratch::new("native-attention-complete");
        let mut control = Store::open_collector(control_scratch.db()).unwrap();
        let control_ids = seed_native_attention_fixture(&mut control);
        enable_age_policy(&mut control);
        install_empty_protection_schema(control_scratch.db().as_path(), &control);
        let mut steps = 0usize;
        let mut removed = 0usize;
        loop {
            let step = control.advance_retention_maintenance(POLICY_NOW).unwrap();
            assert!(step.processed_batch);
            steps += 1;
            removed += step.removed_observations;
            assert!(steps <= 10);
            if step.completed {
                break;
            }
        }
        assert!(steps >= 3);
        assert_eq!(removed, 1201);
        assert_eq!(observation_count(&control), 0);
        assert_eq!(retired_count(&control), 1201);
        assert_eq!(
            control.automatic_retention_status().unwrap().cutoff_unix_ns,
            TARGET_CUTOFF
        );
        for event_id in &control_ids {
            assert_eq!(
                native_attention_metadata(&control, event_id),
                (None, None, None, None, None, None),
                "completed retention must clear all old native-attention metadata"
            );
        }
    }

    #[test]
    fn v2_f01_writer_missing_or_unrecognized_protection_does_not_advance_or_delete() {
        for malformed in [false, true] {
            let scratch = Scratch::new(if malformed {
                "f01-malformed"
            } else {
                "f01-missing"
            });
            let db = scratch.db();
            let mut store = Store::open_collector(&db).unwrap();
            seed_observations(&mut store, 2, eligible_observation);
            enable_age_policy(&mut store);
            crate::WorkspaceLedger::open(&db)
                .unwrap()
                .create_task(
                    Some(&crate::WorkspaceAnchor {
                        harness_id: agenturm_kernel::ExtensionId::parse(SOURCE).unwrap(),
                        session_id: "session-0".into(),
                        worker_id: None,
                        turn_id: None,
                    }),
                    "Synthetic saved task",
                    "Synthetic saved note",
                )
                .unwrap();
            if malformed {
                let sidecar =
                    std::path::PathBuf::from(format!("{}.workspace.sqlite", db.display()));
                Connection::open(sidecar).unwrap().execute_batch(
                    "CREATE TABLE agenturm_e07_protection_meta (singleton INTEGER PRIMARY KEY, history_identity TEXT, schema_version INTEGER);",
                ).unwrap();
            }
            let before = observation_count(&store);
            assert!(store.advance_retention_maintenance(POLICY_NOW).is_err());
            assert_eq!(observation_count(&store), before);
            assert_eq!(retired_count(&store), 0);
            assert!(store.retention_maintenance_status().unwrap().is_none());
        }
    }

    #[test]
    fn v2_f01_writer_missing_workspace_sidecar_does_not_advance_or_delete() {
        let scratch = Scratch::new("f01-missing-workspace-sidecar");
        let db = scratch.db();
        let mut store = Store::open_collector(&db).unwrap();
        seed_observations(&mut store, 2, eligible_observation);
        enable_age_policy(&mut store);
        let sidecar = std::path::PathBuf::from(format!("{}.workspace.sqlite", db.display()));
        assert!(!sidecar.exists());

        let before = observation_count(&store);
        let error = store
            .advance_retention_maintenance(POLICY_NOW)
            .expect_err("missing workspace sidecar must fail closed");
        assert!(matches!(
            error,
            StoreError::Invalid("saved-task or pinned-evidence protection could not be verified")
        ));
        assert_eq!(observation_count(&store), before);
        assert_eq!(retired_count(&store), 0);
        assert!(store.retention_maintenance_status().unwrap().is_none());
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            0
        );
        assert!(
            !sidecar.exists(),
            "writer must not create missing protection state"
        );
    }

    #[test]
    fn v2_f01_writer_classifier_protects_old_rows_and_clamps_rollback() {
        let scratch = Scratch::new("v2-f01-writer");
        let db = scratch.db();
        let mut store = Store::open_collector(&db).unwrap();
        seed_observations(&mut store, 7, |index| match index {
            3 => observation("writer-saved", "session-saved", 60_000),
            4 => {
                let mut row = observation("writer-active", "session-active", 70_000);
                row.kind = ObservationKind::Lifecycle {
                    state: "claimed".into(),
                    reason_code: None,
                };
                row
            }
            5 => observation("writer-boundary", "session-boundary", TARGET_CUTOFF),
            6 => {
                let mut row =
                    observation("writer-worker-turn-active", "session-worker-turn", 70_000);
                row.identity.worker_id = Some("worker-1".into());
                row.identity.turn_id = Some("turn-1".into());
                row.kind = ObservationKind::Lifecycle {
                    state: "claimed".into(),
                    reason_code: None,
                };
                row
            }
            _ => observation(
                &format!("writer-old-{index}"),
                &format!("session-{index}"),
                10_000 + index as u64,
            ),
        });
        enable_age_policy(&mut store);
        crate::WorkspaceLedger::open(&db)
            .unwrap()
            .create_task(
                Some(&crate::WorkspaceAnchor {
                    harness_id: agenturm_kernel::ExtensionId::parse(SOURCE).unwrap(),
                    session_id: "session-saved".into(),
                    worker_id: None,
                    turn_id: None,
                }),
                "Synthetic saved task",
                "Synthetic saved note",
            )
            .unwrap();
        install_empty_protection_schema(&db, &store);

        let step = store.advance_retention_maintenance(POLICY_NOW).unwrap();
        assert!(step.processed_batch && step.completed);
        assert_eq!(step.removed_observations, 3);
        assert_eq!(observation_count(&store), 4);
        assert_eq!(retired_count(&store), 3);
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            TARGET_CUTOFF
        );
        let remaining = store
            .connection
            .prepare("SELECT event_id FROM agenturm_observations ORDER BY event_id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            remaining,
            vec![
                "writer-active".to_owned(),
                "writer-boundary".to_owned(),
                "writer-saved".to_owned(),
                "writer-worker-turn-active".to_owned()
            ]
        );

        // A rolled-back clock cannot move the applied cutoff or remove more rows.
        let rollback = store
            .advance_retention_maintenance(POLICY_NOW - POLICY_AGE)
            .unwrap();
        assert!(!rollback.processed_batch);
        assert_eq!(rollback.removed_observations, 0);
        assert_eq!(observation_count(&store), 4);
        assert_eq!(
            store.automatic_retention_status().unwrap().cutoff_unix_ns,
            TARGET_CUTOFF
        );
    }
}
