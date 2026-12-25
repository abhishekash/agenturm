//! One-shot cleanup with a saved preference. Never installs a retention policy.
use crate::retention::{self, ClassifiedBatch, RetentionCursor};
use crate::retention_plan::{
    RetentionPlanContext, RetentionProtectionSnapshot, read_retention_fact_snapshot,
};
use crate::storage_profile::{StorageCategory, StorageProfileKind};
use crate::{Result, RetentionMaintenanceState, Store, StoreError, WorkspaceLedger};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) const CURSOR: &str = "manual_cleanup_cursor_v1";
const INITIALIZED: &str = "manual_cleanup_protection_v1";
const STALE: StoreError = StoreError::Invalid("cleanup preview expired or changed; preview again");
const UNVERIFIED: StoreError =
    StoreError::Invalid("workspace protection is unavailable or busy; cleanup refused");
const TTL_NS: u64 = 15 * 60 * 1_000_000_000;

#[derive(Serialize)]
pub struct CleanupBatchReport {
    pub dry_run: bool,
    pub profile: StorageProfileKind,
    pub scanned: usize,
    pub eligible: usize,
    pub eligible_by_category: std::collections::BTreeMap<&'static str, usize>,
    pub removed: usize,
    pub more_possible: bool,
    pub preview: Option<String>,
}

fn clock() -> Result<u64> {
    let now = retention::batch_admission_time();
    if now <= 0 {
        return Err(StoreError::Invalid("cleanup clock unavailable"));
    }
    Ok(now as u64)
}

fn plan(
    tx: &Transaction<'_>,
    binding: [u8; 32],
    protection: RetentionProtectionSnapshot,
    now: u64,
    profile: &crate::storage_profile::StorageProfile,
) -> Result<(CleanupBatchReport, ClassifiedBatch)> {
    let state = retention::read_state(tx)?;
    let encoded: String = tx.query_row(
        "SELECT value FROM agenturm_store_meta WHERE key = ?1",
        [crate::storage_profile::STORAGE_PREFERENCES_METADATA_KEY],
        |r| r.get(0),
    )?;
    if crate::storage_profile::StorageProfile::from_json(&encoded).as_ref() != Ok(profile)
        || crate::maintenance::active_job(tx)?
    {
        return Err(STALE);
    }
    let (snapshot, _) = retention::resolve_read_snapshot(tx, None)?;
    let effective = profile.effective();
    let context = RetentionPlanContext::new(
        now,
        profile.version(),
        state.cutoff_unix_ns as u64,
        snapshot,
        StorageCategory::ALL
            .into_iter()
            .map(|cat| (cat, effective.age_limit_ns(cat)))
            .collect(),
    )
    .map_err(|_| StoreError::Invalid("invalid cleanup clock"))?;
    let cursor = tx
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [CURSOR],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|s| serde_json::from_str::<RetentionCursor>(&s))
        .transpose()?;
    let facts = read_retention_fact_snapshot(tx)?;
    let batch = retention::plan_classified_batch(
        tx,
        &context,
        &facts,
        &protection,
        cursor.clone(),
        retention::MAX_RETENTION_BATCH_RECORDS,
    )?;
    // Bind confirmation to this history, snapshot, policy, page and exact eligible
    // rows. Never expose raw event IDs, prompts or cursor values in CLI output.
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            "manual-cleanup-v1",
            binding,
            crate::read_history_identity(tx)?,
            profile,
            &context,
            cursor,
            &batch,
        ),
    )?;
    let token = format!("{now}.{:x}", digest.finalize());
    Ok((
        CleanupBatchReport {
            dry_run: true,
            profile: profile.profile(),
            scanned: batch.scanned,
            eligible: batch.eligible(),
            eligible_by_category: batch.eligible_by_category()?,
            removed: 0,
            more_possible: !batch.exhausted,
            preview: Some(token),
        },
        batch,
    ))
}

fn check_store(store: &Store) -> Result<crate::storage_profile::StorageProfile> {
    store.require_legacy_write_format()?;
    let version: i64 = store
        .connection
        .pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != crate::SCHEMA_VERSION {
        return Err(StoreError::Invalid(
            "cleanup requires a current local history",
        ));
    }
    if store
        .retention_maintenance_status()?
        .is_some_and(|job| job.state == RetentionMaintenanceState::Active)
    {
        return Err(StoreError::Invalid("retention maintenance is active"));
    }
    store.storage_preferences()?.ok_or(StoreError::Invalid(
        "configure a storage preference before using --use-saved",
    ))
}

fn open_existing(path: &Path) -> Result<Store> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(StoreError::Invalid(
            "cleanup requires an existing local history",
        ));
    }
    check_store(&Store::open_read_only(path)?)?;
    let store = Store::open(path)?;
    store.verify_write_admission()?;
    Ok(store)
}

/// Explicit enrollment for histories whose workspace has never tracked pins.
/// Neither preview nor apply can initialize a missing ledger. Never rebuild a
/// lost enrolled ledger: the user must restore the original protection data.
pub fn initialize_protection(path: &Path) -> Result<()> {
    let store = open_existing(path)?;
    let history = store.history_identity()?;
    if store.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM agenturm_store_meta WHERE key = ?1)",
        [INITIALIZED],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(StoreError::Invalid(
            "history already enrolled; restore missing workspace data from backup",
        ));
    }
    let ledger = WorkspaceLedger::open(path).map_err(|_| UNVERIFIED)?;
    crate::evidence_protection::initialize_history_protection(&ledger, &history)
        .map_err(|_| UNVERIFIED)?;
    store.verify_write_admission()?;
    store.connection.execute(
        "INSERT INTO agenturm_store_meta(key,value) VALUES (?1,?2)",
        [INITIALIZED, &history],
    )?;
    Ok(())
}

pub fn preview(path: &Path) -> Result<CleanupBatchReport> {
    let now = clock()?;
    let ledger = WorkspaceLedger::open(path).map_err(|_| UNVERIFIED)?;
    crate::cleanup_preview::with_history_snapshot(path, |store| {
        let profile = check_store(store)?;
        let tx = store.connection.unchecked_transaction()?;
        let protection = crate::maintenance::writer_protection(&tx, path)?;
        ledger.verify_protection_history().map_err(|_| UNVERIFIED)?;
        Ok(plan(&tx, ledger.protection_binding(), protection, now, &profile)?.0)
    })
}

pub fn apply(path: &Path, token: &str) -> Result<CleanupBatchReport> {
    let (time, fingerprint) = token.split_once('.').ok_or(STALE)?;
    let now = time.parse::<u64>().map_err(|_| STALE)?;
    if fingerprint.len() != 64
        || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
        || clock()?.checked_sub(now).is_none_or(|age| age > TTL_NS)
    {
        return Err(STALE);
    }
    let mut store = open_existing(path)?;
    let profile = check_store(&store)?;
    store.verify_write_admission()?;
    // Use the same lock order as evidence maintenance. Hold the workspace
    // reservation until history commit, so a concurrent pin cannot be lost.
    let ledger = WorkspaceLedger::open(path).map_err(|_| UNVERIFIED)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let workspace_id = ledger
        .task_archive_identity()
        .map_err(|_| UNVERIFIED)?
        .ok_or(UNVERIFIED)?;
    let mut sidecar = ledger
        .open_protection_connection(true)
        .map_err(|_| UNVERIFIED)?
        .ok_or(UNVERIFIED)?;
    let guard = sidecar.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let binding = ledger.protection_binding();
    let protection = crate::cleanup_preview::locked_protection(&guard, binding, &tx)?;
    let (mut report, batch) = plan(&tx, binding, protection, now, &profile)?;
    if report.preview.as_deref() != Some(token) {
        return Err(STALE);
    }
    report.preview = None;
    report.dry_run = false;
    if batch.exhausted {
        tx.execute("DELETE FROM agenturm_store_meta WHERE key = ?1", [CURSOR])?;
    } else {
        tx.execute(
            "INSERT INTO agenturm_store_meta(key,value) VALUES (?1,?2)
            ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [CURSOR, &serde_json::to_string(&batch.cursor)?],
        )?;
    }
    if batch.eligible() != 0 {
        report.removed = retention::apply_classified_batch(&tx, batch)?.removed_observations;
        // Expire pre-cleanup snapshots without moving the global ingestion cutoff.
        retention::advance_retention_state(&tx, None)?;
    }
    ledger.verify_protection_history().map_err(|_| UNVERIFIED)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if ledger.task_archive_identity().map_err(|_| UNVERIFIED)? != Some(workspace_id) {
        return Err(UNVERIFIED);
    }
    tx.commit()?;
    Ok(report)
}
