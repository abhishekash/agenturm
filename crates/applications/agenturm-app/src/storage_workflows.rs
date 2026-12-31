//! Storage settings adapter. Store owns profile-preference validation and persistence;
//! this layer exposes the same saved budget and advisory pressure as the CLI.

use agenturm_store::Store;
use agenturm_store::cleanup_preview::{
    self, CategoryCleanupPreview, CleanupPolicyStatus, CleanupPreviewReport,
    CleanupProtectionStatus, CleanupReplayOverhead, CleanupSnapshotStatus, PolicyCategoryStatus,
    ProtectionDimensionStatus, ProtectionState,
};
use agenturm_store::storage_profile::{LimitOrigin, StorageProfile, StorageProfileKind};
use agenturm_store::storage_status::{
    self, ActiveLogicalStatus, AgeLimitStatus, ByteLimitStatus, FilesStatus, FootprintStatus,
    HumanBytes, LimitsStatus, ProfileState, ProfileStatus, ProtectedStatus, SavedPreferencesState,
    StorageStatusKind, StorageStatusReport,
};
use agenturm_ui::{
    StorageAccess, StorageAgeLimit, StorageBudgetPressure, StorageByteLimit,
    StorageCleanupCategory, StorageCleanupCoverage, StorageCleanupPolicyCategory,
    StorageCleanupPreview, StorageCleanupProtection, StorageCleanupQuery, StorageFileView,
    StorageFiles, StorageHumanBytes, StorageLimitOrigin, StorageLimits, StorageLogicalEstimate,
    StorageMaintenance, StoragePolicy, StoragePolicyStamp, StoragePressure,
    StorageProfileKind as UiProfile, StorageProfileState, StorageProtected,
    StorageProtectedComponent, StorageProtectionDimension, StorageProtectionState,
    StorageReplayOverhead, StorageSavedPreferences, StorageSavedPreferencesState,
    StorageSettingsQuery, StorageSettingsView, StorageStatusKind as UiStatus, StorageUsage,
    WorkCommand, WorkResult,
};
use std::path::Path;

pub(super) fn execute(db: &Path, command: &WorkCommand) -> Option<WorkResult> {
    match command {
        WorkCommand::StorageSettings(query) => Some(storage_status(db, query.clone())),
        WorkCommand::PreviewStorageCleanup(query) => Some(cleanup_preview(db, query.clone())),
        WorkCommand::ChangeStorageProfile {
            scope,
            expected_policy,
            expected_saved_preferences,
            profile,
        } => Some(WorkResult::StorageProfileChanged {
            scope: scope.clone(),
            expected_policy: expected_policy.clone(),
            expected_saved_preferences: expected_saved_preferences.clone(),
            result: change_profile(
                db,
                scope,
                expected_policy,
                expected_saved_preferences,
                *profile,
            )
            .map(Box::new),
        }),
        _ => None,
    }
}

fn scope(db: &Path) -> String {
    db.to_string_lossy().into_owned()
}

fn profile_kind(value: StorageProfileKind) -> UiProfile {
    match value {
        StorageProfileKind::Lightweight => UiProfile::Lightweight,
        StorageProfileKind::Balanced => UiProfile::Balanced,
        StorageProfileKind::Observatory => UiProfile::Observatory,
    }
}

fn profile_state(value: ProfileState) -> StorageProfileState {
    match value {
        ProfileState::LegacyUnmanaged => StorageProfileState::LegacyUnmanaged,
        ProfileState::ProfileSelected => StorageProfileState::ProfileSelected,
        ProfileState::Invalid => StorageProfileState::Invalid,
        ProfileState::Unavailable => StorageProfileState::Unavailable,
    }
}

fn origin(value: LimitOrigin) -> StorageLimitOrigin {
    match value {
        LimitOrigin::Profile => StorageLimitOrigin::Profile,
        LimitOrigin::Override => StorageLimitOrigin::Override,
        LimitOrigin::Legacy => StorageLimitOrigin::Legacy,
        LimitOrigin::Default => StorageLimitOrigin::Default,
        LimitOrigin::Protected => StorageLimitOrigin::Protected,
    }
}

fn status_kind(value: StorageStatusKind) -> UiStatus {
    match value {
        StorageStatusKind::Ok => UiStatus::Ok,
        StorageStatusKind::Missing => UiStatus::Missing,
        StorageStatusKind::Error => UiStatus::Error,
    }
}

fn profile_state_cleanup(value: ProfileState) -> StorageProfileState {
    profile_state(value)
}

fn cleanup_status(value: cleanup_preview::CleanupPreviewStatus) -> UiStatus {
    match value {
        cleanup_preview::CleanupPreviewStatus::Ok => UiStatus::Ok,
        cleanup_preview::CleanupPreviewStatus::Missing => UiStatus::Missing,
        cleanup_preview::CleanupPreviewStatus::Error => UiStatus::Error,
    }
}

fn protection_state(value: ProtectionState) -> StorageProtectionState {
    match value {
        ProtectionState::VerifiedClear => StorageProtectionState::VerifiedClear,
        ProtectionState::VerifiedPresent => StorageProtectionState::VerifiedPresent,
        ProtectionState::Unknown => StorageProtectionState::Unknown,
    }
}

fn byte_limit(limit: &ByteLimitStatus) -> StorageByteLimit {
    StorageByteLimit {
        bytes: limit.bytes,
        mib: limit.mib.clone(),
        unlimited: limit.unlimited,
        origin: limit.origin.map(origin),
        reason: limit.reason.clone(),
    }
}

fn age_limit(limit: &AgeLimitStatus) -> StorageAgeLimit {
    StorageAgeLimit {
        age_ns: limit.age_ns,
        human: limit.human.clone(),
        unlimited: limit.unlimited,
        origin: limit.origin.map(origin),
        reason: limit.reason.clone(),
    }
}

fn limits(limits: &LimitsStatus) -> StorageLimits {
    StorageLimits {
        max_bytes: byte_limit(&limits.max_bytes),
        operations: age_limit(&limits.operations),
        telemetry: age_limit(&limits.telemetry),
        host_detail: age_limit(&limits.host_detail),
        summaries: age_limit(&limits.summaries),
        daily_totals: age_limit(&limits.daily_totals),
    }
}

fn policy(profile: &ProfileStatus) -> StoragePolicy {
    StoragePolicy {
        state: profile_state(profile.state),
        managed: profile.managed,
        profile: profile.profile.map(profile_kind),
        version: profile.version,
        reason: profile.reason.clone(),
        limits: limits(&profile.limits),
        protected_categories: profile
            .protected_categories
            .saved_tasks
            .origin
            .map(|_| "saved_tasks".to_string())
            .into_iter()
            .chain(
                profile
                    .protected_categories
                    .pinned_evidence
                    .origin
                    .map(|_| "pinned_evidence".to_string()),
            )
            .collect(),
    }
}

fn file_snapshot(value: &storage_status::FileSnapshot) -> StorageFileView {
    StorageFileView {
        present: value.present,
        bytes: value.bytes,
        allocated_bytes: value.allocated_bytes,
        reason: value.reason.clone(),
    }
}

fn files(files: &FilesStatus) -> StorageFiles {
    StorageFiles {
        main: file_snapshot(&files.main),
        wal: file_snapshot(&files.wal),
        shm: file_snapshot(&files.shm),
        sidecars: files
            .sidecars
            .iter()
            .map(|(name, value)| ((*name).to_string(), file_snapshot(value)))
            .collect(),
    }
}

fn human_bytes(human: &HumanBytes) -> StorageHumanBytes {
    StorageHumanBytes {
        raw_allocation: human.raw_allocation.clone(),
        disk_allocated: human.disk_allocated.clone(),
        main_file: human.main_file.clone(),
        wal_file: human.wal_file.clone(),
        shm_file: human.shm_file.clone(),
        known_sidecars: human.known_sidecars.clone(),
        sqlite_pages: human.sqlite_pages.clone(),
        used_pages: human.used_pages.clone(),
        reusable_pages: human.reusable_pages.clone(),
        known_protected: human.known_protected.clone(),
    }
}

fn usage(
    footprint: &FootprintStatus,
    active: &ActiveLogicalStatus,
    human: &HumanBytes,
) -> StorageUsage {
    StorageUsage {
        raw_allocation_bytes: footprint.raw_allocation_bytes,
        raw_allocation_reason: footprint.raw_allocation_reason.clone(),
        disk_allocated_bytes: footprint.disk_allocated_bytes,
        disk_allocated_reason: footprint.disk_allocated_reason.clone(),
        main_file_bytes: footprint.main_file_bytes,
        wal_file_bytes: footprint.wal_file_bytes,
        shm_file_bytes: footprint.shm_file_bytes,
        sidecar_bytes: footprint.sidecar_bytes,
        sqlite_page_bytes: footprint.sqlite_page_bytes,
        used_page_bytes: footprint.used_page_bytes,
        free_page_bytes: footprint.free_page_bytes,
        page_reason: footprint.page_reason.clone(),
        physical_savings_bytes: footprint.physical_savings_bytes,
        physical_savings_reason: footprint.physical_savings_reason.clone(),
        active_sqlite_page_bytes: active.sqlite_page_bytes,
        active_used_page_bytes: active.used_page_bytes,
        reusable_pages: active.reusable_pages,
        reusable_page_bytes: active.reusable_page_bytes,
        includes_wal_frames: active.includes_wal_frames,
        active_reason: active.reason.clone(),
        active_note: active.note.to_string(),
        human: human_bytes(human),
    }
}

fn protected_component(
    value: &storage_status::ProtectedComponentStatus,
) -> StorageProtectedComponent {
    StorageProtectedComponent {
        bytes: value.bytes,
        mib: value.mib.clone(),
        present: value.present,
        reason: value.reason.clone(),
    }
}

fn protected(
    value: &ProtectedStatus,
    coverage: &storage_status::CoverageStatus,
) -> StorageProtected {
    StorageProtected {
        known_protected_bytes: value.known_protected_bytes,
        reason: value.reason.clone(),
        complete: value.complete,
        coverage_reason: value.coverage_reason.clone(),
        subset_of_physical_total: value.subset_of_physical_total,
        saved_tasks: protected_component(&value.components.saved_tasks),
        review_state: protected_component(&value.components.review_state),
        desktop_attention_state: protected_component(&value.components.desktop_attention_state),
        pinned_evidence: protected_component(&value.components.pinned_evidence),
        physical_complete: coverage.physical.complete,
        physical_reason: coverage.physical.reason.clone(),
        logical_complete: coverage.logical.complete,
        logical_reason: coverage.logical.reason.clone(),
        protected_complete: coverage.protected.complete,
        protected_reason: coverage.protected.reason.clone(),
    }
}

fn filesystem_read_only(db: &Path) -> bool {
    let file = std::fs::metadata(db).is_ok_and(|meta| meta.permissions().readonly());
    let parent = db
        .parent()
        .and_then(|parent| std::fs::metadata(parent).ok())
        .is_some_and(|meta| meta.permissions().readonly());
    file || parent
}

fn access(
    db: &Path,
    report: &StorageStatusReport,
    maintenance: &StorageMaintenance,
) -> (StorageAccess, Option<String>) {
    match report.status {
        StorageStatusKind::Missing => (
            StorageAccess::Missing,
            report
                .reason
                .clone()
                .or_else(|| Some("database file is missing".into())),
        ),
        StorageStatusKind::Error => {
            let reason = report
                .reason
                .clone()
                .unwrap_or_else(|| "storage inspection failed".into());
            let unsupported = reason.contains("not supported")
                || reason.contains("not a recognized")
                || reason.contains("schema version");
            (
                if unsupported {
                    StorageAccess::Unsupported
                } else {
                    StorageAccess::Unavailable
                },
                Some(reason),
            )
        }
        StorageStatusKind::Ok => {
            if maintenance.active {
                return (
                    StorageAccess::Busy,
                    Some("retention maintenance is active · writes wait for completion".into()),
                );
            }
            if filesystem_read_only(db) {
                return (
                    StorageAccess::ReadOnly,
                    Some(
                        "database or state directory is read-only · mutations are disabled".into(),
                    ),
                );
            }
            (StorageAccess::Ready, None)
        }
    }
}

fn maintenance(db: &Path, status: StorageStatusKind) -> StorageMaintenance {
    if !matches!(status, StorageStatusKind::Ok) {
        return StorageMaintenance {
            active: false,
            state: None,
            cutoff_unix_ns: None,
            batches_committed: None,
            removed_observations: None,
            reason: Some("storage database is not readable".into()),
        };
    }
    match Store::open_read_only(db).and_then(|store| store.retention_maintenance_status()) {
        Ok(Some(status)) => {
            let state = match status.state {
                agenturm_store::RetentionMaintenanceState::Active => "active",
                agenturm_store::RetentionMaintenanceState::Completed => "completed",
                agenturm_store::RetentionMaintenanceState::Cancelled => "cancelled",
            };
            StorageMaintenance {
                active: matches!(state, "active"),
                state: Some(state),
                cutoff_unix_ns: Some(status.cutoff_unix_ns),
                batches_committed: Some(status.batches_committed),
                removed_observations: Some(status.removed_observations),
                reason: None,
            }
        }
        Ok(None) => StorageMaintenance {
            active: false,
            state: None,
            cutoff_unix_ns: None,
            batches_committed: None,
            removed_observations: None,
            reason: None,
        },
        Err(error) => StorageMaintenance {
            active: false,
            state: None,
            cutoff_unix_ns: None,
            batches_committed: None,
            removed_observations: None,
            reason: Some(format!("maintenance status unavailable: {error}")),
        },
    }
}

fn saved_preferences(report: &StorageStatusReport) -> StorageSavedPreferences {
    let state = match report.saved_preferences_state {
        SavedPreferencesState::Absent => StorageSavedPreferencesState::Absent,
        SavedPreferencesState::Valid => StorageSavedPreferencesState::Valid,
        SavedPreferencesState::Invalid => StorageSavedPreferencesState::Invalid,
        SavedPreferencesState::Unavailable => StorageSavedPreferencesState::Unavailable,
    };
    let Some(saved) = report.saved_preferences.as_ref() else {
        return StorageSavedPreferences {
            state,
            profile: None,
            max_bytes: StorageByteLimit {
                bytes: None,
                mib: None,
                unlimited: None,
                origin: None,
                reason: Some(match state {
                    StorageSavedPreferencesState::Absent => "no saved budget preference".into(),
                    StorageSavedPreferencesState::Invalid => "saved preference is invalid".into(),
                    StorageSavedPreferencesState::Unavailable => {
                        "saved preference is unavailable".into()
                    }
                    StorageSavedPreferencesState::Valid => {
                        "saved preference was not returned".into()
                    }
                }),
            },
            pressure: StorageBudgetPressure {
                level: StoragePressure::Unknown,
                measured_bytes: report.footprint.raw_allocation_bytes,
                budget_bytes: None,
                overage_bytes: None,
                reason: Some(
                    match state {
                        StorageSavedPreferencesState::Absent => "saved_budget_absent",
                        StorageSavedPreferencesState::Invalid => "saved_budget_invalid",
                        StorageSavedPreferencesState::Unavailable => "saved_budget_unavailable",
                        StorageSavedPreferencesState::Valid => "saved_budget_unavailable",
                    }
                    .into(),
                ),
            },
        };
    };
    let effective = saved.effective();
    let max_bytes = effective.max_bytes.value;
    let pressure =
        agenturm_store::storage_pressure_status(report.footprint.raw_allocation_bytes, max_bytes);
    let level = match pressure.level {
        agenturm_store::StoragePressureLevel::Unknown => StoragePressure::Unknown,
        agenturm_store::StoragePressureLevel::Unlimited => StoragePressure::Unlimited,
        agenturm_store::StoragePressureLevel::Normal => StoragePressure::Normal,
        agenturm_store::StoragePressureLevel::Warning => StoragePressure::Warning,
        agenturm_store::StoragePressureLevel::High => StoragePressure::High,
        agenturm_store::StoragePressureLevel::AtLimit => StoragePressure::AtLimit,
        agenturm_store::StoragePressureLevel::OverBudget => StoragePressure::OverBudget,
    };
    StorageSavedPreferences {
        state,
        profile: Some(match saved.profile() {
            StorageProfileKind::Lightweight => UiProfile::Lightweight,
            StorageProfileKind::Balanced => UiProfile::Balanced,
            StorageProfileKind::Observatory => UiProfile::Observatory,
        }),
        max_bytes: StorageByteLimit {
            bytes: max_bytes,
            mib: max_bytes.map(|bytes| format!("{:.2}", bytes as f64 / 1_048_576.0)),
            unlimited: Some(max_bytes.is_none()),
            origin: Some(origin(effective.max_bytes.origin)),
            reason: None,
        },
        pressure: StorageBudgetPressure {
            level,
            measured_bytes: pressure.measured_bytes,
            budget_bytes: pressure.budget_bytes,
            overage_bytes: pressure.overage_bytes,
            reason: pressure.reason,
        },
    }
}

pub(super) fn view_from_report(db: &Path, report: &StorageStatusReport) -> StorageSettingsView {
    let maintenance = maintenance(db, report.status);
    let (access, access_reason) = access(db, report, &maintenance);
    let database = &report.database;
    StorageSettingsView {
        scope: scope(db),
        status: status_kind(report.status),
        status_reason: report.reason.clone(),
        user_version: database.user_version,
        journal_mode: database.journal_mode.clone(),
        sqlite_page_bytes: database.sqlite_page_bytes,
        page_size: database.page_size,
        page_count: database.page_count,
        free_pages: database.free_pages,
        used_pages: database.used_pages,
        database_read_only: matches!(report.status, StorageStatusKind::Ok)
            .then_some(matches!(access, StorageAccess::ReadOnly)),
        access,
        access_reason,
        maintenance,
        policy: policy(&report.profile),
        saved_preferences: saved_preferences(report),
        files: files(&report.files),
        usage: usage(&report.footprint, &report.active_logical, &report.human),
        protected: protected(&report.protected, &report.coverage),
        cleanup_preview: None,
    }
}

pub(super) fn storage_status(db: &Path, query: StorageSettingsQuery) -> WorkResult {
    let report = storage_status::inspect_storage_status(db);
    let view = view_from_report(db, &report);
    WorkResult::StorageSettings {
        view: Box::new(view),
        expected_policy: query.expected_policy,
        expected_saved_preferences: query.expected_saved_preferences,
    }
}

fn cleanup_policy_category(value: &PolicyCategoryStatus) -> StorageCleanupPolicyCategory {
    StorageCleanupPolicyCategory {
        age_limit_ns: value.age_limit_ns,
        cutoff_unix_ns: value.cutoff_unix_ns,
        unlimited: value.unlimited,
        origin: value.origin.map(origin),
        policy_applies: value.policy_applies,
        reason: value.reason.clone(),
    }
}

fn cleanup_category(value: &CategoryCleanupPreview) -> StorageCleanupCategory {
    StorageCleanupCategory {
        policy_applies: value.policy_applies,
        age_limit_ns: value.age_limit_ns,
        cutoff_unix_ns: value.cutoff_unix_ns,
        origin: value.origin.map(origin),
        scanned_records: value.scanned_records,
        eligible_records: value.eligible_records,
        protected_records: value.protected_records,
        unknown_protection_records: value.unknown_protection_records,
        retained_records: value.retained_records,
        eligible_row_bytes_estimate: value.eligible_row_bytes_estimate,
        partial: value.partial,
        reason: value.reason.clone(),
    }
}

fn protection_dimension(value: &ProtectionDimensionStatus) -> StorageProtectionDimension {
    StorageProtectionDimension {
        state: protection_state(value.state),
        verified: value.verified,
        eligible: value.eligible,
        matched_records: value.matched_records,
        observed_objects: value.observed_objects,
        reason: value.reason.clone(),
    }
}

fn cleanup_protection(value: &CleanupProtectionStatus) -> StorageCleanupProtection {
    StorageCleanupProtection {
        saved_tasks: protection_dimension(&value.saved_tasks),
        pinned_evidence: protection_dimension(&value.pinned_evidence),
        unresolved: protection_dimension(&value.unresolved),
        complete: value.complete,
        record_protection_verified: value.record_protection_verified,
        coverage_reason: value.coverage_reason.clone(),
    }
}

fn cleanup_replay(value: &CleanupReplayOverhead) -> StorageReplayOverhead {
    StorageReplayOverhead {
        receipts_retained: value.receipts_retained,
        request_receipts_note: value.request_receipts_note.to_string(),
        retired_identity_rows_per_eligible_record: value.retired_identity_rows_per_eligible_record,
        estimated_retired_identity_rows_added: value.estimated_retired_identity_rows_added,
        partial: value.partial,
        telemetry_payload_note: value.telemetry_payload_note.to_string(),
        note: value.note.to_string(),
    }
}

pub(super) fn preview_from_report(
    report: &CleanupPreviewReport,
    scope: String,
) -> StorageCleanupPreview {
    let CleanupSnapshotStatus {
        present: snapshot_present,
        read_only: snapshot_read_only,
        user_version: snapshot_user_version,
        journal_mode: snapshot_journal_mode,
        history_snapshot_id,
        receipt_watermark,
        existing_retention_cutoff_unix_ns,
        minimum_snapshot_id,
        reason: snapshot_reason,
    } = &report.snapshot;
    let CleanupPolicyStatus {
        profile_state: state,
        managed,
        profile,
        version,
        reason: policy_reason,
        max_bytes,
        max_bytes_origin,
        limits,
    } = &report.policy;
    StorageCleanupPreview {
        scope,
        status: cleanup_status(report.status),
        reason: report.reason.clone(),
        dry_run: report.dry_run,
        read_only: report.read_only,
        evaluated_at_unix_ns: report.evaluated_at_unix_ns,
        snapshot_present: *snapshot_present,
        snapshot_read_only: *snapshot_read_only,
        snapshot_user_version: *snapshot_user_version,
        snapshot_journal_mode: snapshot_journal_mode.clone(),
        history_snapshot_id: history_snapshot_id.as_ref().map(ToString::to_string),
        receipt_watermark: *receipt_watermark,
        existing_retention_cutoff_unix_ns: *existing_retention_cutoff_unix_ns,
        minimum_snapshot_id: minimum_snapshot_id.as_ref().map(ToString::to_string),
        snapshot_reason: snapshot_reason.clone(),
        profile_state: profile_state_cleanup(*state),
        managed: *managed,
        profile: profile.map(profile_kind),
        version: *version,
        policy_reason: policy_reason.clone(),
        max_bytes: *max_bytes,
        max_bytes_origin: max_bytes_origin.map(origin),
        limits: limits
            .iter()
            .map(|(name, value)| (name.clone(), cleanup_policy_category(value)))
            .collect(),
        protection: cleanup_protection(&report.protection),
        coverage: StorageCleanupCoverage {
            complete: report.coverage.complete,
            scan_complete: report.coverage.scan_complete,
            counts_partial: report.coverage.counts_partial,
            protection_complete: report.coverage.protection_complete,
            reason: report.coverage.reason.clone(),
            pages_scanned: report.coverage.pages_scanned,
            records_scanned: report.coverage.records_scanned,
            page_size: report.coverage.page_size,
            max_pages: report.coverage.max_pages,
            max_records: report.coverage.max_records,
            truncated: report.coverage.truncated,
        },
        categories: report
            .categories
            .iter()
            .map(|(name, value)| (name.clone(), cleanup_category(value)))
            .collect(),
        logical_estimate: StorageLogicalEstimate {
            scanned_records: report.logical_estimate.scanned_records,
            eligible_records: report.logical_estimate.eligible_records,
            protected_records: report.logical_estimate.protected_records,
            unknown_protection_records: report.logical_estimate.unknown_protection_records,
            retained_records: report.logical_estimate.retained_records,
            unknown_category_records: report.logical_estimate.unknown_category_records,
            eligible_row_bytes_estimate: report.logical_estimate.eligible_row_bytes_estimate,
            partial: report.logical_estimate.partial,
            note: report.logical_estimate.note.to_string(),
        },
        physical_savings_bytes: report.physical_savings_bytes,
        physical_savings_reason: report.physical_savings_reason.clone(),
        replay_overhead: cleanup_replay(&report.replay_overhead),
    }
}

pub(super) fn cleanup_preview(db: &Path, query: StorageCleanupQuery) -> WorkResult {
    let result = if query.scope != scope(db) {
        Err("Storage scope changed before cleanup preview".into())
    } else if let Some(expected) = &query.expected_policy {
        let report = storage_status::inspect_storage_status(db);
        let view = view_from_report(db, &report);
        if view.policy.stamp() != *expected {
            Err("Storage policy changed before cleanup preview".into())
        } else {
            Ok(preview_from_report(
                &cleanup_preview::inspect_cleanup_preview(db),
                query.scope.clone(),
            ))
        }
    } else {
        Ok(preview_from_report(
            &cleanup_preview::inspect_cleanup_preview(db),
            query.scope.clone(),
        ))
    };
    WorkResult::StorageCleanupPreview {
        scope: query.scope,
        expected_policy: query.expected_policy,
        result: result.map(Box::new),
    }
}

fn change_profile(
    db: &Path,
    requested_scope: &str,
    expected_policy: &StoragePolicyStamp,
    expected_saved_preferences: &StorageSavedPreferences,
    profile: UiProfile,
) -> Result<StorageSettingsView, String> {
    if requested_scope != scope(db) {
        return Err("Storage scope changed before profile application".into());
    }
    let report = storage_status::inspect_storage_status(db);
    let view = view_from_report(db, &report);
    if view.policy.stamp() != *expected_policy {
        return Err("Storage policy changed before profile application".into());
    }
    if !view
        .saved_preferences
        .same_selection(expected_saved_preferences)
    {
        return Err("Saved storage preference changed before profile application".into());
    }
    if let Some(reason) = view.profile_change_refusal() {
        return Err(reason.into());
    }
    let profile = match profile {
        UiProfile::Lightweight => StorageProfileKind::Lightweight,
        UiProfile::Balanced => StorageProfileKind::Balanced,
        UiProfile::Observatory => StorageProfileKind::Observatory,
    };
    let mut store = Store::open(db).map_err(|error| error.to_string())?;
    store
        .save_storage_preferences(&StorageProfile::preset(profile))
        .map_err(|error| error.to_string())?;
    let report = storage_status::inspect_storage_status(db);
    let updated = view_from_report(db, &report);
    if updated.policy.stamp() != *expected_policy {
        return Err(
            "Active storage policy changed while saving preferences; saved preference remains separate from active policy"
                .into(),
        );
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root =
                std::env::temp_dir().join(format!("agenturm-g06-{}-{nonce}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn storage_workflows_save_preference_without_changing_active_policy() {
        let root = TempRoot::new();
        let db = root.0.join("history.sqlite");
        drop(Store::open(&db).expect("synthetic store"));

        let WorkResult::StorageSettings { view, .. } = storage_status(
            &db,
            StorageSettingsQuery {
                scope: None,
                expected_policy: None,
                expected_saved_preferences: None,
            },
        ) else {
            panic!("status handler returned another result");
        };
        assert_eq!(*view.scope, db.to_string_lossy());
        assert_eq!(view.status, UiStatus::Ok);
        let before = *view;

        let WorkResult::StorageCleanupPreview { result, .. } = cleanup_preview(
            &db,
            StorageCleanupQuery {
                scope: before.scope.clone(),
                expected_policy: Some(before.policy.stamp()),
            },
        ) else {
            panic!("preview handler returned another result");
        };
        let preview = result.expect("read-only cleanup preview");
        assert!(preview.dry_run);
        assert!(preview.read_only);
        assert_eq!(preview.scope, before.scope);
        assert_eq!(preview.physical_savings_bytes, None);

        let WorkResult::StorageProfileChanged { result, .. } = execute(
            &db,
            &WorkCommand::ChangeStorageProfile {
                scope: before.scope.clone(),
                expected_policy: before.policy.stamp(),
                expected_saved_preferences: before.saved_preferences.clone(),
                profile: UiProfile::Observatory,
            },
        )
        .expect("profile handler") else {
            panic!("profile handler returned another result");
        };
        let updated = result.expect("saved user preference");
        assert_eq!(
            updated.saved_preferences.profile,
            Some(UiProfile::Observatory)
        );
        assert_eq!(
            updated.saved_preferences.pressure.level,
            StoragePressure::Unlimited
        );
        assert_eq!(updated.policy.stamp(), before.policy.stamp());

        let WorkResult::StorageSettings { view: after, .. } = storage_status(
            &db,
            StorageSettingsQuery {
                scope: Some(before.scope.clone()),
                expected_policy: Some(before.policy.stamp()),
                expected_saved_preferences: Some(before.saved_preferences.clone()),
            },
        ) else {
            panic!("status handler returned another result");
        };
        assert_eq!(
            after.policy.stamp(),
            before.policy.stamp(),
            "saving a preference must not alter the effective policy"
        );
        assert_eq!(
            after.saved_preferences.profile,
            Some(UiProfile::Observatory),
            "saved preference must survive a fresh status read"
        );
        assert_eq!(after.status, before.status);
        let store = Store::open_read_only(&db).expect("reopen synthetic store");
        assert_eq!(
            store.storage_preferences().unwrap().unwrap().profile(),
            StorageProfileKind::Observatory
        );
    }

    #[test]
    fn storage_workflows_preview_and_refused_saves_never_perform_writes() {
        let root = TempRoot::new();
        let db = root.0.join("history.sqlite");
        drop(Store::open(&db).expect("synthetic store"));
        let WorkResult::StorageSettings { view, .. } = storage_status(
            &db,
            StorageSettingsQuery {
                scope: None,
                expected_policy: None,
                expected_saved_preferences: None,
            },
        ) else {
            panic!("status handler returned another result");
        };
        let before = fs::read(&db).expect("read synthetic db");
        let mut stale_policy = view.policy.stamp();
        stale_policy.version = Some(99);

        let WorkResult::StorageCleanupPreview {
            scope,
            expected_policy,
            result,
        } = cleanup_preview(
            &db,
            StorageCleanupQuery {
                scope: view.scope.clone(),
                expected_policy: Some(view.policy.stamp()),
            },
        )
        else {
            panic!("preview handler returned another result");
        };
        assert_eq!(scope, view.scope);
        assert_eq!(expected_policy, Some(view.policy.stamp()));
        let preview = result.expect("dry-run preview");
        assert!(preview.dry_run && preview.read_only);
        assert_eq!(
            fs::read(&db).expect("db remains readable"),
            before,
            "cleanup preview must not write the database"
        );

        let WorkResult::StorageProfileChanged { result, .. } = execute(
            &db,
            &WorkCommand::ChangeStorageProfile {
                scope: view.scope.clone(),
                expected_policy: stale_policy.clone(),
                expected_saved_preferences: view.saved_preferences.clone(),
                profile: UiProfile::Lightweight,
            },
        )
        .expect("profile handler") else {
            panic!("profile handler returned another result");
        };
        assert!(
            result.unwrap_err().contains("policy changed"),
            "stale policy must refuse instead of writing"
        );
        assert_eq!(
            fs::read(&db).expect("db unchanged after refused save"),
            before
        );
        let report = agenturm_store::storage_status::inspect_storage_status(&db);
        assert_eq!(
            report.saved_preferences_state,
            agenturm_store::storage_status::SavedPreferencesState::Absent,
            "refused save writes no preference"
        );

        // The preview itself never deletes or alters saved preferences even
        // when the policy snapshot used for it is stale.
        let stale = cleanup_preview(
            &db,
            StorageCleanupQuery {
                scope: view.scope.clone(),
                expected_policy: Some(stale_policy),
            },
        );
        let WorkResult::StorageCleanupPreview { result, .. } = stale else {
            panic!("preview handler returned another result");
        };
        assert!(result.unwrap_err().contains("policy changed"));
        assert_eq!(
            fs::read(&db).expect("db unchanged after stale preview"),
            before
        );
    }
}
