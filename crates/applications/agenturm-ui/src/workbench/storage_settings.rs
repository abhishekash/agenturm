//! Operator-owned storage settings with explicit policy identity and dry-run cleanup preview.
//! This surface never deletes data, activates a store format, or shells out to the storage CLI.

use super::*;
use std::collections::BTreeMap;

pub const STORAGE_PROFILES: [StorageProfileKind; 3] = [
    StorageProfileKind::Lightweight,
    StorageProfileKind::Balanced,
    StorageProfileKind::Observatory,
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StorageProfileKind {
    Lightweight,
    Balanced,
    Observatory,
}

impl StorageProfileKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lightweight => "lightweight",
            Self::Balanced => "balanced",
            Self::Observatory => "observatory",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StorageProfileState {
    LegacyUnmanaged,
    ProfileSelected,
    Invalid,
    Unavailable,
}

impl StorageProfileState {
    fn label(self) -> &'static str {
        match self {
            Self::LegacyUnmanaged => "legacy_unmanaged",
            Self::ProfileSelected => "profile_selected",
            Self::Invalid => "invalid",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageLimitOrigin {
    Profile,
    Override,
    Legacy,
    Default,
    Protected,
}

impl StorageLimitOrigin {
    fn label(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Override => "override",
            Self::Legacy => "legacy",
            Self::Default => "default",
            Self::Protected => "protected",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageStatusKind {
    Ok,
    Missing,
    Error,
}

impl StorageStatusKind {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageAccess {
    Ready,
    ReadOnly,
    Busy,
    Unsupported,
    Missing,
    Unavailable,
}

impl StorageAccess {
    fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::ReadOnly => "read_only",
            Self::Busy => "busy",
            Self::Unsupported => "unsupported",
            Self::Missing => "missing",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoragePressure {
    Normal,
    Warning,
    High,
    WithinBudget,
    AtLimit,
    OverBudget,
    Unlimited,
    Unknown,
}

impl StoragePressure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warning => "warning",
            Self::High => "high",
            Self::WithinBudget => "within_budget",
            Self::AtLimit => "at_limit",
            Self::OverBudget => "over_budget",
            Self::Unlimited => "unlimited",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageSavedPreferencesState {
    Absent,
    Valid,
    Invalid,
    Unavailable,
}

impl StorageSavedPreferencesState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Valid => "valid",
            Self::Invalid => "invalid",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageBudgetPressure {
    pub level: StoragePressure,
    pub measured_bytes: Option<u64>,
    pub budget_bytes: Option<u64>,
    pub overage_bytes: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageSavedPreferences {
    pub state: StorageSavedPreferencesState,
    pub profile: Option<StorageProfileKind>,
    pub max_bytes: StorageByteLimit,
    pub pressure: StorageBudgetPressure,
}

impl StorageSavedPreferences {
    pub fn same_selection(&self, other: &Self) -> bool {
        self.state == other.state
            && self.profile == other.profile
            && self.max_bytes == other.max_bytes
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageByteLimit {
    pub bytes: Option<u64>,
    pub mib: Option<String>,
    pub unlimited: Option<bool>,
    pub origin: Option<StorageLimitOrigin>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageAgeLimit {
    pub age_ns: Option<u64>,
    pub human: Option<String>,
    pub unlimited: Option<bool>,
    pub origin: Option<StorageLimitOrigin>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageLimits {
    pub max_bytes: StorageByteLimit,
    pub operations: StorageAgeLimit,
    pub telemetry: StorageAgeLimit,
    pub host_detail: StorageAgeLimit,
    pub summaries: StorageAgeLimit,
    pub daily_totals: StorageAgeLimit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoragePolicy {
    pub state: StorageProfileState,
    pub managed: Option<bool>,
    pub profile: Option<StorageProfileKind>,
    pub version: Option<u32>,
    pub reason: Option<String>,
    pub limits: StorageLimits,
    pub protected_categories: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct StoragePolicyStamp {
    pub state: StorageProfileState,
    pub profile: Option<StorageProfileKind>,
    pub version: Option<u32>,
    pub max_bytes: Option<u64>,
    pub max_bytes_unlimited: Option<bool>,
    pub operations_age_ns: Option<u64>,
    pub telemetry_age_ns: Option<u64>,
    pub host_detail_age_ns: Option<u64>,
    pub summaries_age_ns: Option<u64>,
    pub daily_totals_age_ns: Option<u64>,
}

impl StoragePolicy {
    pub fn stamp(&self) -> StoragePolicyStamp {
        StoragePolicyStamp {
            state: self.state,
            profile: self.profile,
            version: self.version,
            max_bytes: self.limits.max_bytes.bytes,
            max_bytes_unlimited: self.limits.max_bytes.unlimited,
            operations_age_ns: self.limits.operations.age_ns,
            telemetry_age_ns: self.limits.telemetry.age_ns,
            host_detail_age_ns: self.limits.host_detail.age_ns,
            summaries_age_ns: self.limits.summaries.age_ns,
            daily_totals_age_ns: self.limits.daily_totals.age_ns,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageFileView {
    pub present: Option<bool>,
    pub bytes: Option<u64>,
    pub allocated_bytes: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageFiles {
    pub main: StorageFileView,
    pub wal: StorageFileView,
    pub shm: StorageFileView,
    pub sidecars: BTreeMap<String, StorageFileView>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageUsage {
    pub raw_allocation_bytes: Option<u64>,
    pub raw_allocation_reason: Option<String>,
    pub disk_allocated_bytes: Option<u64>,
    pub disk_allocated_reason: Option<String>,
    pub main_file_bytes: Option<u64>,
    pub wal_file_bytes: Option<u64>,
    pub shm_file_bytes: Option<u64>,
    pub sidecar_bytes: Option<u64>,
    pub sqlite_page_bytes: Option<u64>,
    pub used_page_bytes: Option<u64>,
    pub free_page_bytes: Option<u64>,
    pub page_reason: Option<String>,
    pub physical_savings_bytes: Option<u64>,
    pub physical_savings_reason: Option<String>,
    pub active_sqlite_page_bytes: Option<u64>,
    pub active_used_page_bytes: Option<u64>,
    pub reusable_pages: Option<u64>,
    pub reusable_page_bytes: Option<u64>,
    pub includes_wal_frames: Option<bool>,
    pub active_reason: Option<String>,
    pub active_note: String,
    pub human: StorageHumanBytes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageHumanBytes {
    pub raw_allocation: Option<String>,
    pub disk_allocated: Option<String>,
    pub main_file: Option<String>,
    pub wal_file: Option<String>,
    pub shm_file: Option<String>,
    pub known_sidecars: Option<String>,
    pub sqlite_pages: Option<String>,
    pub used_pages: Option<String>,
    pub reusable_pages: Option<String>,
    pub known_protected: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageProtectedComponent {
    pub bytes: Option<u64>,
    pub mib: Option<String>,
    pub present: Option<bool>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageProtected {
    pub known_protected_bytes: Option<u64>,
    pub reason: Option<String>,
    pub complete: bool,
    pub coverage_reason: Option<String>,
    pub subset_of_physical_total: bool,
    pub saved_tasks: StorageProtectedComponent,
    pub review_state: StorageProtectedComponent,
    pub desktop_attention_state: StorageProtectedComponent,
    pub pinned_evidence: StorageProtectedComponent,
    pub physical_complete: bool,
    pub physical_reason: Option<String>,
    pub logical_complete: bool,
    pub logical_reason: Option<String>,
    pub protected_complete: bool,
    pub protected_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageMaintenance {
    pub active: bool,
    pub state: Option<&'static str>,
    pub cutoff_unix_ns: Option<u64>,
    pub batches_committed: Option<u64>,
    pub removed_observations: Option<u64>,
    pub reason: Option<String>,
}

impl StorageMaintenance {
    fn label(&self) -> &'static str {
        match self.state {
            Some("active") => "active",
            Some("completed") => "completed",
            Some("cancelled") => "cancelled",
            Some(other) => other,
            None => "idle",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageSettingsView {
    pub scope: String,
    pub status: StorageStatusKind,
    pub status_reason: Option<String>,
    pub user_version: Option<u64>,
    pub journal_mode: Option<String>,
    pub sqlite_page_bytes: Option<u64>,
    pub page_size: Option<u64>,
    pub page_count: Option<u64>,
    pub free_pages: Option<u64>,
    pub used_pages: Option<u64>,
    pub database_read_only: Option<bool>,
    pub access: StorageAccess,
    pub access_reason: Option<String>,
    pub maintenance: StorageMaintenance,
    pub policy: StoragePolicy,
    pub saved_preferences: StorageSavedPreferences,
    pub files: StorageFiles,
    pub usage: StorageUsage,
    pub protected: StorageProtected,
    pub cleanup_preview: Option<StorageCleanupPreview>,
}

impl StorageSettingsView {
    pub fn pressure(&self) -> StoragePressure {
        let max = &self.policy.limits.max_bytes;
        if max.unlimited == Some(true) {
            return StoragePressure::Unlimited;
        }
        match (max.bytes, self.usage.raw_allocation_bytes) {
            (Some(limit), Some(used)) if used > limit => StoragePressure::OverBudget,
            (Some(limit), Some(used)) if used == limit => StoragePressure::AtLimit,
            (Some(_), Some(_)) => StoragePressure::WithinBudget,
            _ => StoragePressure::Unknown,
        }
    }

    pub fn profile_change_refusal(&self) -> Option<&'static str> {
        match self.access {
            StorageAccess::ReadOnly => Some("Storage is read-only · preference saves are disabled"),
            StorageAccess::Busy => {
                Some("Storage is busy · finish active maintenance or the current writer first")
            }
            StorageAccess::Unsupported => {
                Some("Storage preference saves are unsupported for this database")
            }
            StorageAccess::Missing => Some("Storage database is missing · no preference to save"),
            StorageAccess::Unavailable => {
                Some("Storage is unavailable · preference saves are disabled")
            }
            StorageAccess::Ready if self.maintenance.active => {
                Some("Retention maintenance is active · save the preference after it finishes")
            }
            StorageAccess::Ready => None,
        }
    }

    pub fn cleanup_preview_refusal(&self) -> Option<&'static str> {
        match self.access {
            StorageAccess::Missing => {
                Some("Storage database is missing · cleanup preview is unavailable")
            }
            StorageAccess::Unavailable => {
                Some("Storage is unavailable · cleanup preview is disabled")
            }
            StorageAccess::Unsupported => Some(
                "Storage status is unsupported for this database · cleanup preview is unavailable",
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageProtectionState {
    VerifiedClear,
    VerifiedPresent,
    Unknown,
}

impl StorageProtectionState {
    #[allow(dead_code)]
    fn label(self) -> &'static str {
        match self {
            Self::VerifiedClear => "verified_clear",
            Self::VerifiedPresent => "verified_present",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageProtectionDimension {
    pub state: StorageProtectionState,
    pub verified: bool,
    pub eligible: bool,
    pub matched_records: u64,
    pub observed_objects: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupProtection {
    pub saved_tasks: StorageProtectionDimension,
    pub pinned_evidence: StorageProtectionDimension,
    pub unresolved: StorageProtectionDimension,
    pub complete: bool,
    pub record_protection_verified: bool,
    pub coverage_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupCoverage {
    pub complete: bool,
    pub scan_complete: bool,
    pub counts_partial: bool,
    pub protection_complete: bool,
    pub reason: Option<String>,
    pub pages_scanned: u64,
    pub records_scanned: u64,
    pub page_size: u64,
    pub max_pages: u64,
    pub max_records: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupCategory {
    pub policy_applies: bool,
    pub age_limit_ns: Option<u64>,
    pub cutoff_unix_ns: Option<u64>,
    pub origin: Option<StorageLimitOrigin>,
    pub scanned_records: u64,
    pub eligible_records: u64,
    pub protected_records: u64,
    pub unknown_protection_records: u64,
    pub retained_records: u64,
    pub eligible_row_bytes_estimate: u64,
    pub partial: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageLogicalEstimate {
    pub scanned_records: u64,
    pub eligible_records: u64,
    pub protected_records: u64,
    pub unknown_protection_records: u64,
    pub retained_records: u64,
    pub unknown_category_records: u64,
    pub eligible_row_bytes_estimate: u64,
    pub partial: bool,
    pub note: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageReplayOverhead {
    pub receipts_retained: bool,
    pub request_receipts_note: String,
    pub retired_identity_rows_per_eligible_record: u64,
    pub estimated_retired_identity_rows_added: u64,
    pub partial: bool,
    pub telemetry_payload_note: String,
    pub note: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupPreview {
    pub scope: String,
    pub status: StorageStatusKind,
    pub reason: Option<String>,
    pub dry_run: bool,
    pub read_only: bool,
    pub evaluated_at_unix_ns: Option<u64>,
    pub snapshot_present: Option<bool>,
    pub snapshot_read_only: Option<bool>,
    pub snapshot_user_version: Option<u64>,
    pub snapshot_journal_mode: Option<String>,
    pub history_snapshot_id: Option<String>,
    pub receipt_watermark: Option<u64>,
    pub existing_retention_cutoff_unix_ns: Option<u64>,
    pub minimum_snapshot_id: Option<String>,
    pub snapshot_reason: Option<String>,
    pub profile_state: StorageProfileState,
    pub managed: Option<bool>,
    pub profile: Option<StorageProfileKind>,
    pub version: Option<u32>,
    pub policy_reason: Option<String>,
    pub max_bytes: Option<u64>,
    pub max_bytes_origin: Option<StorageLimitOrigin>,
    pub limits: BTreeMap<String, StorageCleanupPolicyCategory>,
    pub protection: StorageCleanupProtection,
    pub coverage: StorageCleanupCoverage,
    pub categories: BTreeMap<String, StorageCleanupCategory>,
    pub logical_estimate: StorageLogicalEstimate,
    pub physical_savings_bytes: Option<u64>,
    pub physical_savings_reason: Option<String>,
    pub replay_overhead: StorageReplayOverhead,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupPolicyCategory {
    pub age_limit_ns: Option<u64>,
    pub cutoff_unix_ns: Option<u64>,
    pub unlimited: Option<bool>,
    pub origin: Option<StorageLimitOrigin>,
    pub policy_applies: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageSettingsQuery {
    pub scope: Option<String>,
    pub expected_policy: Option<StoragePolicyStamp>,
    pub expected_saved_preferences: Option<StorageSavedPreferences>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCleanupQuery {
    pub scope: String,
    pub expected_policy: Option<StoragePolicyStamp>,
}

fn option_value<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "unknown".into(), |value| value.to_string())
}

fn bool_value(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

fn present_value(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "present",
        Some(false) => "missing",
        None => "unknown",
    }
}

fn bytes_text(bytes: Option<u64>, human: Option<&str>, reason: Option<&str>) -> String {
    match bytes {
        Some(bytes) => format!("{bytes} bytes ({})", human.unwrap_or("unknown MiB")),
        None => format!("unknown ({})", reason.unwrap_or("unavailable")),
    }
}

fn file_bytes_text(file: &StorageFileView, human: Option<&str>) -> String {
    bytes_text(file.bytes, human, file.reason.as_deref())
}

fn byte_limit_text(limit: &StorageByteLimit) -> String {
    match (limit.bytes, limit.unlimited, limit.origin) {
        (Some(bytes), Some(false), Some(origin)) => format!(
            "{bytes} bytes ({}) · origin {}",
            limit.mib.as_deref().unwrap_or("unknown MiB"),
            origin.label()
        ),
        (None, Some(true), Some(origin)) => {
            let mut text = format!("unlimited · origin {}", origin.label());
            if let Some(reason) = &limit.reason {
                text.push_str(" · ");
                text.push_str(reason);
            }
            text
        }
        _ => format!(
            "unknown ({})",
            limit.reason.as_deref().unwrap_or("unavailable")
        ),
    }
}

fn age_limit_text(limit: &StorageAgeLimit) -> String {
    match (limit.age_ns, limit.unlimited, limit.origin) {
        (Some(age_ns), Some(false), Some(origin)) => format!(
            "{age_ns} ns ({}) · origin {}",
            limit.human.as_deref().unwrap_or("unknown"),
            origin.label()
        ),
        (None, Some(true), Some(origin)) => {
            let mut text = format!("unlimited · origin {}", origin.label());
            if let Some(reason) = &limit.reason {
                text.push_str(" · ");
                text.push_str(reason);
            }
            text
        }
        _ => format!(
            "unknown ({})",
            limit.reason.as_deref().unwrap_or("unavailable")
        ),
    }
}

#[allow(dead_code)]
fn protection_dimension_text(label: &str, dimension: &StorageProtectionDimension) -> String {
    let mut text = format!(
        "{label} {} · verified {} · eligible {} · matched {} records · observed objects {}",
        dimension.state.label(),
        dimension.verified,
        dimension.eligible,
        dimension.matched_records,
        option_value(dimension.observed_objects)
    );
    if let Some(reason) = &dimension.reason {
        text.push_str(" · ");
        text.push_str(reason);
    }
    text
}

#[allow(dead_code)]
fn policy_category_text(
    name: &str,
    policy: &StorageCleanupPolicyCategory,
    category: Option<&StorageCleanupCategory>,
) -> Vec<String> {
    let mut lines = vec![format!(
        "  {name}: policy applies {} · age limit {} · cutoff {} · unlimited {} · origin {}",
        policy.policy_applies,
        option_value(policy.age_limit_ns),
        option_value(policy.cutoff_unix_ns),
        bool_value(policy.unlimited),
        policy.origin.map_or("unknown", StorageLimitOrigin::label)
    )];
    if let Some(reason) = &policy.reason {
        lines.push(format!("    policy reason: {reason}"));
    }
    if let Some(category) = category {
        let mut text = format!(
            "    scanned {} · eligible {} · protected {} · unknown protection {} · retained {} · eligible row bytes estimate {} bytes · partial {}",
            category.scanned_records,
            category.eligible_records,
            category.protected_records,
            category.unknown_protection_records,
            category.retained_records,
            category.eligible_row_bytes_estimate,
            category.partial
        );
        if let Some(reason) = &category.reason {
            text.push_str(" · ");
            text.push_str(reason);
        }
        lines.push(text);
    }
    lines
}

pub(super) struct Settings {
    view: StorageSettingsView,
    cursor: usize,
    staged_profile: Option<StorageProfileKind>,
    notice: Option<String>,
    scroll: u16,
    standalone: bool,
    technical: bool,
}

impl Settings {
    pub(super) fn new(view: StorageSettingsView, standalone: bool) -> Self {
        Self {
            view,
            cursor: 0,
            staged_profile: None,
            notice: None,
            scroll: 0,
            standalone,
            technical: false,
        }
    }

    pub(super) fn apply_status(
        &mut self,
        view: StorageSettingsView,
        expected_policy: Option<&StoragePolicyStamp>,
        expected_saved_preferences: Option<&StorageSavedPreferences>,
    ) {
        if expected_policy != Some(&self.view.policy.stamp())
            || !expected_saved_preferences
                .is_some_and(|expected| self.view.saved_preferences.same_selection(expected))
            || view.scope != self.view.scope
        {
            self.notice = Some(if view.scope != self.view.scope {
                "Discarded a storage status response for another scope".into()
            } else if !expected_saved_preferences
                .is_some_and(|expected| self.view.saved_preferences.same_selection(expected))
            {
                "Discarded a stale saved-preference response".into()
            } else {
                "Discarded a stale storage status response".into()
            });
            return;
        }
        let policy_changed = view.policy.stamp() != self.view.policy.stamp();
        let access_changed = view.access != self.view.access;
        self.view = view;
        if policy_changed {
            self.staged_profile = None;
            self.view.cleanup_preview = None;
            self.notice = Some("Storage policy changed · review the refreshed status".into());
        } else if access_changed {
            self.staged_profile = None;
            self.view.cleanup_preview = None;
            self.notice = Some("Storage access changed · staged preference cleared".into());
        } else {
            self.notice = Some("Storage status refreshed".into());
        }
    }

    pub(super) fn apply_preview(
        &mut self,
        scope: &str,
        expected_policy: Option<&StoragePolicyStamp>,
        preview: StorageCleanupPreview,
    ) {
        if scope != self.view.scope
            || preview.scope != self.view.scope
            || expected_policy != Some(&self.view.policy.stamp())
        {
            self.notice = Some("Discarded a stale cleanup preview".into());
            return;
        }
        self.view.cleanup_preview = Some(preview);
        self.notice = Some("Cleanup preview refreshed · dry run only, no deletion".into());
    }

    pub(super) fn apply_preview_failed(
        &mut self,
        scope: &str,
        expected_policy: Option<&StoragePolicyStamp>,
        reason: String,
    ) {
        if scope != self.view.scope || expected_policy != Some(&self.view.policy.stamp()) {
            self.notice = Some("Discarded a stale cleanup preview result".into());
            return;
        }
        self.view.cleanup_preview = None;
        self.notice = Some(format!("Cleanup preview not loaded: {reason}"));
    }

    pub(super) fn apply_profile_changed(
        &mut self,
        scope: &str,
        expected_policy: Option<&StoragePolicyStamp>,
        expected_saved_preferences: Option<&StorageSavedPreferences>,
        result: Result<StorageSettingsView, String>,
    ) {
        if scope != self.view.scope
            || expected_policy != Some(&self.view.policy.stamp())
            || !expected_saved_preferences
                .is_some_and(|expected| self.view.saved_preferences.same_selection(expected))
        {
            self.notice = Some("Discarded a stale preference save result".into());
            return;
        }
        match result {
            Ok(view) if view.scope == self.view.scope => {
                self.staged_profile = None;
                let selected = view
                    .saved_preferences
                    .profile
                    .map(StorageProfileKind::label);
                let changed = view.saved_preferences != self.view.saved_preferences;
                self.view = view;
                self.view.cleanup_preview = None;
                self.notice = Some(match (changed, selected) {
                    (true, Some(profile)) => format!("Saved storage preference: {profile}"),
                    (true, None) => "Storage preference saved".into(),
                    (false, _) => "Storage preference unchanged".into(),
                });
            }
            Ok(_) => {
                self.notice = Some("Discarded a preference response for another scope".into());
            }
            Err(reason) => {
                // Keep the staged choice so a failed save can be retried with
                // the same explicit confirmation instead of losing input.
                self.notice = Some(format!("Preference not saved: {reason}"));
            }
        }
    }

    fn refresh(&mut self) -> WorkInput {
        self.notice = None;
        WorkInput::Command(WorkCommand::StorageSettings(StorageSettingsQuery {
            scope: Some(self.view.scope.clone()),
            expected_policy: Some(self.view.policy.stamp()),
            expected_saved_preferences: Some(self.view.saved_preferences.clone()),
        }))
    }

    fn preview(&mut self) -> WorkInput {
        if let Some(reason) = self.view.cleanup_preview_refusal() {
            self.notice = Some(reason.into());
            return WorkInput::None;
        }
        self.notice = None;
        WorkInput::Command(WorkCommand::PreviewStorageCleanup(StorageCleanupQuery {
            scope: self.view.scope.clone(),
            expected_policy: Some(self.view.policy.stamp()),
        }))
    }

    fn apply_staged(&mut self) -> WorkInput {
        let Some(profile) = self.staged_profile else {
            self.notice =
                Some("Choose a profile with Enter first · a second Enter applies it".into());
            return WorkInput::None;
        };
        if let Some(reason) = self.view.profile_change_refusal() {
            self.notice = Some(reason.into());
            return WorkInput::None;
        }
        self.notice = None;
        WorkInput::Command(WorkCommand::ChangeStorageProfile {
            scope: self.view.scope.clone(),
            expected_policy: self.view.policy.stamp(),
            expected_saved_preferences: self.view.saved_preferences.clone(),
            profile,
        })
    }

    fn select_profile(&mut self, profile: StorageProfileKind) {
        if let Some(reason) = self.view.profile_change_refusal() {
            self.notice = Some(reason.into());
            return;
        }
        if self.staged_profile == Some(profile) {
            return;
        }
        if self.staged_profile.is_none() && self.view.saved_preferences.profile == Some(profile) {
            self.notice = Some(format!(
                "Storage preference already selected: {}",
                profile.label()
            ));
            return;
        }
        self.staged_profile = Some(profile);
        self.notice = Some(format!(
            "Staged {} preference · Enter again or Ctrl+S saves · Esc cancels",
            profile.label()
        ));
    }

    pub(super) fn key(&mut self, key: event::KeyEvent) -> WorkInput {
        let control = key.modifiers.contains(event::KeyModifiers::CONTROL);
        match key.code {
            event::KeyCode::Char('#') if !control => {
                self.technical = !self.technical;
                self.scroll = 0;
                return WorkInput::None;
            }
            event::KeyCode::Esc => {
                if self.staged_profile.take().is_some() {
                    self.notice = Some("Preference change cancelled · no changes applied".into());
                    return WorkInput::None;
                }
                self.notice = None;
                return if self.standalone {
                    WorkInput::Close
                } else {
                    WorkInput::Back
                };
            }
            event::KeyCode::Char('p') | event::KeyCode::Char('P') if !control => {
                return self.preview();
            }
            event::KeyCode::Char('r') | event::KeyCode::Char('R') if !control => {
                return self.refresh();
            }
            event::KeyCode::Char('s') | event::KeyCode::Char('S') if control => {
                return self.apply_staged();
            }
            event::KeyCode::Up | event::KeyCode::BackTab => {
                self.cursor = (self.cursor + 3) % 4;
                self.notice = None;
                return WorkInput::None;
            }
            event::KeyCode::Down | event::KeyCode::Tab => {
                self.cursor = (self.cursor + 1) % 4;
                self.notice = None;
                return WorkInput::None;
            }
            event::KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(6);
                return WorkInput::None;
            }
            event::KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(6);
                return WorkInput::None;
            }
            event::KeyCode::Enter | event::KeyCode::Char(' ') => {
                if self.cursor < STORAGE_PROFILES.len() {
                    let profile = STORAGE_PROFILES[self.cursor];
                    if self.staged_profile == Some(profile) {
                        return self.apply_staged();
                    }
                    self.select_profile(profile);
                } else {
                    return self.preview();
                }
            }
            _ => {}
        }
        WorkInput::None
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, pending: bool, status: Option<&str>) {
        let chunks = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .split(frame.area());
        frame.render_widget(
            Paragraph::new(" Agenturm / Storage settings").style(heading_style()),
            chunks[0],
        );

        let view = &self.view;
        let policy = &view.policy;
        let usage = &view.usage;
        let human = &usage.human;
        let mut lines: Vec<Line<'static>> = Vec::new();

        lines.push(Line::from(format!(
            " Storage: status {} · access {} ({}) · read-only {}",
            view.status.label(),
            view.access.label(),
            view.access_reason.as_deref().unwrap_or("no restriction"),
            bool_value(view.database_read_only)
        )));
        if let Some(reason) = &view.status_reason {
            lines.push(Line::from(format!(" Status reason: {reason}")));
        }
        let age = |limit: &StorageAgeLimit| {
            if limit.unlimited == Some(true) {
                "unlimited".to_owned()
            } else {
                limit.human.clone().unwrap_or_else(|| "unknown".to_owned())
            }
        };
        let size = |bytes: Option<u64>, human: Option<&str>| match (bytes, human) {
            (Some(_), Some(human)) => human.to_owned(),
            (Some(bytes), None) => format!("{bytes} bytes"),
            (None, _) => "unknown".to_owned(),
        };
        if self.technical {
            lines.push(Line::from(format!(
                " Maintenance: state {} · cutoff {} ns · batches {} · removed observations {}",
                view.maintenance.label(),
                option_value(view.maintenance.cutoff_unix_ns),
                option_value(view.maintenance.batches_committed),
                option_value(view.maintenance.removed_observations)
            )));
            if let Some(reason) = &view.maintenance.reason {
                lines.push(Line::from(format!(" Maintenance reason: {reason}")));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(format!(
                " Profile: state {} · selected {} · managed {} · version {}",
                policy.state.label(),
                policy.profile.map_or("unknown", StorageProfileKind::label),
                bool_value(policy.managed),
                option_value(policy.version)
            )));
            if let Some(reason) = &policy.reason {
                lines.push(Line::from(format!(" Profile reason: {reason}")));
            }
            lines.push(Line::from(format!(
                " Max bytes: {} · pressure: {} · usage window: {}/{} pages · journal {}",
                byte_limit_text(&policy.limits.max_bytes),
                view.pressure().label(),
                option_value(view.used_pages),
                option_value(view.page_count),
                option_value(view.journal_mode.as_deref())
            )));
            let saved = &view.saved_preferences;
            lines.push(Line::from(format!(
                " Saved budget (advisory): state {} · profile {} · limit {} · pressure {} · measured {} bytes · overage {} bytes",
                saved.state.label(),
                saved.profile.map_or("unknown", StorageProfileKind::label),
                byte_limit_text(&saved.max_bytes),
                saved.pressure.level.label(),
                option_value(saved.pressure.measured_bytes),
                option_value(saved.pressure.overage_bytes),
            )));
            if let Some(reason) = &saved.pressure.reason {
                lines.push(Line::from(format!(" Saved budget reason: {reason}")));
            }
            lines.push(Line::from(
                " Saved budget is advisory only · active retention policy above is unchanged",
            ));
            lines.push(Line::from(format!(
                " Retention limits: operations {} · telemetry {} · host detail {} · summaries {} · daily totals {}",
                age_limit_text(&policy.limits.operations),
                age_limit_text(&policy.limits.telemetry),
                age_limit_text(&policy.limits.host_detail),
                age_limit_text(&policy.limits.summaries),
                age_limit_text(&policy.limits.daily_totals)
            )));
            lines.push(Line::from(format!(
                " Protected categories: {} · data: {} · coverage {} ({}) · subset of physical total {}",
                if policy.protected_categories.is_empty() {
                    "unknown".to_string()
                } else {
                    policy.protected_categories.join(", ")
                },
                bytes_text(
                    view.protected.known_protected_bytes,
                    human.known_protected.as_deref(),
                    view.protected.reason.as_deref()
                ),
                if view.protected.complete { "complete" } else { "incomplete" },
                view.protected.coverage_reason.as_deref().unwrap_or("no reason"),
                view.protected.subset_of_physical_total
            )));
            lines.push(Line::from(format!(
                " Protected components: saved tasks {} · review state {} · desktop attention {} · pinned evidence {}",
                bytes_text(view.protected.saved_tasks.bytes, view.protected.saved_tasks.mib.as_deref(), view.protected.saved_tasks.reason.as_deref()),
                bytes_text(view.protected.review_state.bytes, view.protected.review_state.mib.as_deref(), view.protected.review_state.reason.as_deref()),
                bytes_text(view.protected.desktop_attention_state.bytes, view.protected.desktop_attention_state.mib.as_deref(), view.protected.desktop_attention_state.reason.as_deref()),
                bytes_text(view.protected.pinned_evidence.bytes, view.protected.pinned_evidence.mib.as_deref(), view.protected.pinned_evidence.reason.as_deref()),
            )));
            lines.push(Line::from(format!(
                " Usage (measured): raw allocation {} · disk allocated {}",
                bytes_text(
                    usage.raw_allocation_bytes,
                    human.raw_allocation.as_deref(),
                    usage.raw_allocation_reason.as_deref()
                ),
                bytes_text(
                    usage.disk_allocated_bytes,
                    human.disk_allocated.as_deref(),
                    usage.disk_allocated_reason.as_deref()
                ),
            )));
            lines.push(Line::from(format!(
                " Files: main {} · WAL {} · SHM {} · known sidecars {}",
                file_bytes_text(&view.files.main, human.main_file.as_deref()),
                file_bytes_text(&view.files.wal, human.wal_file.as_deref()),
                file_bytes_text(&view.files.shm, human.shm_file.as_deref()),
                human.known_sidecars.as_deref().unwrap_or("unknown")
            )));
            for (name, file) in &view.files.sidecars {
                lines.push(Line::from(format!(
                    " Sidecar {name}: {} · present {} · allocated {}",
                    file_bytes_text(file, None),
                    present_value(file.present),
                    bytes_text(file.allocated_bytes, None, file.reason.as_deref())
                )));
            }
            lines.push(Line::from(format!(
                " Active logical: SQLite pages {} · used pages {} · reusable pages {}",
                bytes_text(
                    usage.active_sqlite_page_bytes,
                    human.sqlite_pages.as_deref(),
                    usage.active_reason.as_deref()
                ),
                bytes_text(
                    usage.active_used_page_bytes,
                    human.used_pages.as_deref(),
                    usage.active_reason.as_deref()
                ),
                match (usage.reusable_pages, usage.reusable_page_bytes) {
                    (Some(pages), bytes) => format!(
                        "{pages} pages / {}",
                        bytes_text(
                            bytes,
                            human.reusable_pages.as_deref(),
                            usage.active_reason.as_deref()
                        )
                    ),
                    (None, _) => format!(
                        "unknown ({})",
                        usage.active_reason.as_deref().unwrap_or("unavailable")
                    ),
                }
            )));
            lines.push(Line::from(format!(
                " Usage details: SQLite page bytes {} · used page bytes {} · free page bytes {} · includes WAL frames {} · savings {}",
                bytes_text(usage.sqlite_page_bytes, human.sqlite_pages.as_deref(), usage.page_reason.as_deref()),
                bytes_text(usage.used_page_bytes, human.used_pages.as_deref(), usage.page_reason.as_deref()),
                bytes_text(usage.free_page_bytes, None, usage.page_reason.as_deref()),
                bool_value(usage.includes_wal_frames),
                bytes_text(usage.physical_savings_bytes, None, usage.physical_savings_reason.as_deref()),
            )));
            lines.push(Line::from(format!(" Logical note: {}", usage.active_note)));
            lines.push(Line::from(format!(
                " Coverage: physical {} ({}) · logical {} ({}) · protected {} ({}) · page size {} · page count {}",
                if view.protected.physical_complete { "complete" } else { "incomplete" },
                view.protected.physical_reason.as_deref().unwrap_or("no reason"),
                if view.protected.logical_complete { "complete" } else { "incomplete" },
                view.protected.logical_reason.as_deref().unwrap_or("no reason"),
                if view.protected.protected_complete { "complete" } else { "incomplete" },
                view.protected.protected_reason.as_deref().unwrap_or("no reason"),
                option_value(view.page_size), option_value(view.page_count)
            )));
            lines.push(Line::from(format!(
                " Database: user_version {} · read_only {} · SQLite page bytes {}",
                option_value(view.user_version),
                bool_value(view.database_read_only),
                option_value(view.sqlite_page_bytes)
            )));
            lines.push(Line::from(""));
            if let Some(preview) = &view.cleanup_preview {
                lines.push(Line::from(format!(
                    " Cleanup preview: status {} · dry run {} · read-only {} · evaluated {} ns",
                    preview.status.label(),
                    preview.dry_run,
                    preview.read_only,
                    option_value(preview.evaluated_at_unix_ns)
                )));
                if let Some(reason) = &preview.reason {
                    lines.push(Line::from(format!(" Preview reason: {reason}")));
                }
                lines.push(Line::from(format!(
                    " Physical savings: {}",
                    bytes_text(
                        preview.physical_savings_bytes,
                        None,
                        preview.physical_savings_reason.as_deref()
                    )
                )));
                lines.push(Line::from(format!(
                    " Cleanup estimate: scanned {} · eligible {} · protected {} · retained {} · partial {}",
                    preview.logical_estimate.scanned_records,
                    preview.logical_estimate.eligible_records,
                    preview.logical_estimate.protected_records,
                    preview.logical_estimate.retained_records,
                    preview.logical_estimate.partial
                )));
                lines.push(Line::from(format!(
                    " Estimate note: {}",
                    preview.logical_estimate.note
                )));
            } else {
                let preview_label = match view.cleanup_preview_refusal() {
                    Some(reason) => format!("Cleanup preview unavailable: {reason}"),
                    None => "Cleanup preview not loaded · dry run only, no deletion".into(),
                };
                lines.push(Line::from(format!(" {preview_label}")));
            }
        } else {
            lines.push(Line::from(if view.maintenance.active {
                " Maintenance: active · writes wait for completion"
            } else {
                " Maintenance: none running"
            }));
            let profile = match policy.state {
                StorageProfileState::LegacyUnmanaged => {
                    "Legacy history · no managed profile; history remains unlimited".to_owned()
                }
                StorageProfileState::ProfileSelected => format!(
                    "selected {} · managed retention",
                    policy.profile.map_or("profile", StorageProfileKind::label)
                ),
                StorageProfileState::Invalid => {
                    "Profile: invalid · review storage settings".to_owned()
                }
                StorageProfileState::Unavailable => "Profile: unavailable".to_owned(),
            };
            lines.push(Line::from(format!(" Profile: {profile}")));
            let budget = match view.saved_preferences.profile {
                Some(profile) => format!(
                    "{} profile · {}",
                    profile.label(),
                    if view.saved_preferences.max_bytes.unlimited == Some(true) {
                        "unlimited".to_owned()
                    } else {
                        size(
                            view.saved_preferences.max_bytes.bytes,
                            view.saved_preferences.max_bytes.mib.as_deref(),
                        )
                    }
                ),
                None => "none saved".to_owned(),
            };
            let pressure = match view.saved_preferences.pressure.level {
                StoragePressure::WithinBudget | StoragePressure::Normal => "within budget",
                StoragePressure::AtLimit => "at limit",
                StoragePressure::OverBudget => "over budget",
                StoragePressure::Warning | StoragePressure::High => "near limit",
                StoragePressure::Unlimited => "unlimited",
                StoragePressure::Unknown => "budget status unknown",
            };
            lines.push(Line::from(format!(" Saved budget: {budget} · {pressure}")));
            lines.push(Line::from(format!(
                " Measured: {} used · {} limit",
                size(usage.raw_allocation_bytes, human.raw_allocation.as_deref()),
                if policy.limits.max_bytes.unlimited == Some(true) {
                    "unlimited".to_owned()
                } else {
                    size(
                        policy.limits.max_bytes.bytes,
                        policy.limits.max_bytes.mib.as_deref(),
                    )
                }
            )));
            lines.push(Line::from(format!(
                " Retention: operations {} · telemetry {} · host detail {} · summaries {} · daily totals {}",
                age(&policy.limits.operations), age(&policy.limits.telemetry), age(&policy.limits.host_detail), age(&policy.limits.summaries), age(&policy.limits.daily_totals)
            )));
            let protected_status = if view.protected.complete {
                "complete"
            } else {
                "incomplete"
            };
            lines.push(Line::from(format!(
                " Protected data: {} · coverage {protected_status} · {}",
                size(
                    view.protected.known_protected_bytes,
                    human.known_protected.as_deref()
                ),
                if policy.protected_categories.is_empty() {
                    "categories unknown".to_owned()
                } else {
                    policy.protected_categories.join(", ")
                }
            )));
            lines.push(Line::from(format!(
                " Database: {} disk allocated · {} main file · cleanup preview is a dry run",
                size(usage.disk_allocated_bytes, human.disk_allocated.as_deref()),
                size(view.files.main.bytes, human.main_file.as_deref())
            )));
            lines.push(Line::from(""));
            match &view.cleanup_preview {
                Some(preview) => lines.push(Line::from(format!(
                    " Cleanup preview: dry run · {} eligible records · {} protected · no deletion performed",
                    preview.logical_estimate.eligible_records,
                    preview.logical_estimate.protected_records
                ))),
                None => lines.push(Line::from(format!(
                    " {}",
                    match view.cleanup_preview_refusal() {
                        Some(reason) => format!("Cleanup preview unavailable: {reason}"),
                        None => "Cleanup preview not loaded · dry run only, no deletion".to_owned(),
                    }
                ))),
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(format!(
            " Preference save: {}",
            view.profile_change_refusal()
                .unwrap_or("ready · deliberate action required")
        )));
        let staged = self
            .staged_profile
            .map_or("none", StorageProfileKind::label);
        lines.push(Line::from(format!(" Staged preference: {staged}")));
        lines.push(Line::from(""));
        for (index, profile) in STORAGE_PROFILES.iter().enumerate() {
            let selected = self.cursor == index;
            let marker = if selected { "›" } else { " " };
            let current = if view.saved_preferences.profile == Some(*profile) {
                " · current"
            } else {
                ""
            };
            let staged = if self.staged_profile == Some(*profile) {
                " · staged"
            } else {
                ""
            };
            let text = format!(
                "{marker} Save profile preference: {}{current}{staged}",
                profile.label()
            );
            lines.push(if selected {
                Line::from(text).style(selection_style())
            } else {
                Line::from(text)
            });
        }
        let preview_selected = self.cursor == STORAGE_PROFILES.len();
        let preview_text = format!(
            "{} Preview cleanup (dry run): read-only preview; no deletion or policy change",
            if preview_selected { "›" } else { " " }
        );
        lines.push(if preview_selected {
            Line::from(preview_text).style(selection_style())
        } else {
            Line::from(preview_text)
        });

        let body_height = usize::from(chunks[1].height);
        let scroll_limit = lines.len().saturating_sub(body_height) as u16;
        self.scroll = self.scroll.min(scroll_limit);
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((self.scroll, 0))
                .block(panel(
                    " storage profile, measured usage and dry-run cleanup preview ",
                )),
            chunks[1],
        );

        let footer = [
            components::legend(
                if self.staged_profile.is_some() {
                    "Down/Up choose · Enter/Ctrl+S save staged · # details · Esc cancel · P preview · R refresh"
                } else {
                    "Down/Up choose · Enter stage preference · # details · Esc back · P preview · R refresh"
                },
                chunks[2],
            ),
            components::legend(
                "Enter twice saves the preference · Esc closes without saving",
                chunks[2],
            ),
            Line::from(
                self.notice
                    .clone()
                    .or_else(|| status.map(str::to_owned))
                    .or_else(|| pending.then(|| "Reading storage status…".into()))
                    .unwrap_or_default(),
            ),
        ];
        frame.render_widget(
            Paragraph::new(footer.to_vec())
                .wrap(Wrap { trim: false })
                .style(theme::footer()),
            chunks[2],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn no_limit() -> StorageByteLimit {
        StorageByteLimit {
            bytes: Some(1024),
            mib: Some("0.001 MiB".into()),
            unlimited: Some(false),
            origin: Some(StorageLimitOrigin::Profile),
            reason: None,
        }
    }

    fn no_age() -> StorageAgeLimit {
        StorageAgeLimit {
            age_ns: Some(60_000_000_000),
            human: Some("1m".into()),
            unlimited: Some(false),
            origin: Some(StorageLimitOrigin::Profile),
            reason: None,
        }
    }

    fn fixture_view(profile: Option<StorageProfileKind>) -> StorageSettingsView {
        let empty_file = StorageFileView {
            present: Some(true),
            bytes: Some(1024),
            allocated_bytes: Some(4096),
            reason: None,
        };
        let component = StorageProtectedComponent {
            bytes: Some(0),
            mib: Some("0 MiB".into()),
            present: Some(true),
            reason: None,
        };
        StorageSettingsView {
            scope: "/tmp/synthetic-history.sqlite".into(),
            status: StorageStatusKind::Ok,
            status_reason: None,
            user_version: Some(3),
            journal_mode: Some("wal".into()),
            sqlite_page_bytes: Some(4096),
            page_size: Some(4096),
            page_count: Some(1),
            free_pages: Some(0),
            used_pages: Some(1),
            database_read_only: Some(false),
            access: StorageAccess::Ready,
            access_reason: None,
            maintenance: StorageMaintenance {
                active: false,
                state: None,
                cutoff_unix_ns: None,
                batches_committed: None,
                removed_observations: None,
                reason: None,
            },
            policy: StoragePolicy {
                state: StorageProfileState::ProfileSelected,
                managed: Some(true),
                profile: Some(StorageProfileKind::Balanced),
                version: Some(1),
                reason: None,
                limits: StorageLimits {
                    max_bytes: no_limit(),
                    operations: no_age(),
                    telemetry: no_age(),
                    host_detail: no_age(),
                    summaries: no_age(),
                    daily_totals: no_age(),
                },
                protected_categories: vec!["saved_tasks".into()],
            },
            saved_preferences: StorageSavedPreferences {
                state: if profile.is_some() {
                    StorageSavedPreferencesState::Valid
                } else {
                    StorageSavedPreferencesState::Absent
                },
                profile,
                max_bytes: no_limit(),
                pressure: StorageBudgetPressure {
                    level: StoragePressure::WithinBudget,
                    measured_bytes: Some(1024),
                    budget_bytes: Some(2048),
                    overage_bytes: Some(0),
                    reason: None,
                },
            },
            files: StorageFiles {
                main: empty_file.clone(),
                wal: empty_file.clone(),
                shm: empty_file.clone(),
                sidecars: BTreeMap::new(),
            },
            usage: StorageUsage {
                raw_allocation_bytes: Some(1024),
                raw_allocation_reason: None,
                disk_allocated_bytes: Some(4096),
                disk_allocated_reason: None,
                main_file_bytes: Some(1024),
                wal_file_bytes: None,
                shm_file_bytes: None,
                sidecar_bytes: None,
                sqlite_page_bytes: Some(4096),
                used_page_bytes: Some(4096),
                free_page_bytes: Some(0),
                page_reason: None,
                physical_savings_bytes: None,
                physical_savings_reason: None,
                active_sqlite_page_bytes: Some(4096),
                active_used_page_bytes: Some(4096),
                reusable_pages: Some(0),
                reusable_page_bytes: Some(0),
                includes_wal_frames: Some(true),
                active_reason: None,
                active_note: "synthetic".into(),
                human: StorageHumanBytes {
                    raw_allocation: Some("1.0 KiB".into()),
                    disk_allocated: Some("4.0 KiB".into()),
                    main_file: Some("1.0 KiB".into()),
                    wal_file: None,
                    shm_file: None,
                    known_sidecars: Some("0 B".into()),
                    sqlite_pages: Some("1.0 KiB".into()),
                    used_pages: Some("1.0 KiB".into()),
                    reusable_pages: Some("0 B".into()),
                    known_protected: Some("0 B".into()),
                },
            },
            protected: StorageProtected {
                known_protected_bytes: Some(0),
                reason: None,
                complete: true,
                coverage_reason: None,
                subset_of_physical_total: true,
                saved_tasks: component.clone(),
                review_state: component.clone(),
                desktop_attention_state: component.clone(),
                pinned_evidence: component,
                physical_complete: true,
                physical_reason: None,
                logical_complete: true,
                logical_reason: None,
                protected_complete: true,
                protected_reason: None,
            },
            cleanup_preview: None,
        }
    }

    fn fixture_preview(scope: &str, view: &StorageSettingsView) -> StorageCleanupPreview {
        StorageCleanupPreview {
            scope: scope.into(),
            status: StorageStatusKind::Ok,
            reason: None,
            dry_run: true,
            read_only: true,
            evaluated_at_unix_ns: Some(1),
            snapshot_present: Some(true),
            snapshot_read_only: Some(true),
            snapshot_user_version: Some(3),
            snapshot_journal_mode: Some("wal".into()),
            history_snapshot_id: None,
            receipt_watermark: None,
            existing_retention_cutoff_unix_ns: None,
            minimum_snapshot_id: None,
            snapshot_reason: None,
            profile_state: StorageProfileState::ProfileSelected,
            managed: Some(true),
            profile: Some(StorageProfileKind::Balanced),
            version: Some(1),
            policy_reason: None,
            max_bytes: view.policy.limits.max_bytes.bytes,
            max_bytes_origin: Some(StorageLimitOrigin::Profile),
            limits: BTreeMap::new(),
            protection: StorageCleanupProtection {
                saved_tasks: StorageProtectionDimension {
                    state: StorageProtectionState::VerifiedPresent,
                    verified: true,
                    eligible: true,
                    matched_records: 0,
                    observed_objects: Some(0),
                    reason: None,
                },
                pinned_evidence: StorageProtectionDimension {
                    state: StorageProtectionState::VerifiedPresent,
                    verified: true,
                    eligible: true,
                    matched_records: 0,
                    observed_objects: Some(0),
                    reason: None,
                },
                unresolved: StorageProtectionDimension {
                    state: StorageProtectionState::VerifiedPresent,
                    verified: true,
                    eligible: true,
                    matched_records: 0,
                    observed_objects: Some(0),
                    reason: None,
                },
                complete: true,
                record_protection_verified: true,
                coverage_reason: None,
            },
            coverage: StorageCleanupCoverage {
                complete: true,
                scan_complete: true,
                counts_partial: false,
                protection_complete: true,
                reason: None,
                pages_scanned: 1,
                records_scanned: 0,
                page_size: 4096,
                max_pages: 1,
                max_records: 1,
                truncated: false,
            },
            categories: BTreeMap::new(),
            logical_estimate: StorageLogicalEstimate {
                scanned_records: 0,
                eligible_records: 0,
                protected_records: 0,
                unknown_protection_records: 0,
                retained_records: 0,
                unknown_category_records: 0,
                eligible_row_bytes_estimate: 0,
                partial: false,
                note: "synthetic".into(),
            },
            physical_savings_bytes: Some(0),
            physical_savings_reason: None,
            replay_overhead: StorageReplayOverhead {
                receipts_retained: true,
                request_receipts_note: "synthetic".into(),
                retired_identity_rows_per_eligible_record: 0,
                estimated_retired_identity_rows_added: 0,
                partial: false,
                telemetry_payload_note: "synthetic".into(),
                note: "synthetic".into(),
            },
        }
    }

    fn key(code: event::KeyCode) -> event::KeyEvent {
        event::KeyEvent::new(code, event::KeyModifiers::NONE)
    }

    #[test]
    fn storage_settings_profile_stages_then_saves_explicitly_and_cancel_clears_without_write() {
        let view = fixture_view(None);
        let mut settings = Settings::new(view.clone(), false);
        assert!(matches!(
            settings.key(key(event::KeyCode::Enter)),
            WorkInput::None
        ));
        assert_eq!(
            settings.staged_profile,
            Some(StorageProfileKind::Lightweight)
        );
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("Staged")
        );

        // Proxy for cancel: Escape clears the staged profile with no command.
        assert!(matches!(
            settings.key(key(event::KeyCode::Esc)),
            WorkInput::None
        ));
        assert!(settings.staged_profile.is_none());
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("cancelled")
        );

        // An explicit second Enter on the staged profile saves it with exact authority.
        settings.key(key(event::KeyCode::Enter));
        let input = settings.key(key(event::KeyCode::Enter));
        match input {
            WorkInput::Command(WorkCommand::ChangeStorageProfile {
                scope,
                expected_policy,
                expected_saved_preferences,
                profile,
            }) => {
                assert_eq!(scope, view.scope);
                assert_eq!(expected_policy, view.policy.stamp());
                assert_eq!(expected_saved_preferences, view.saved_preferences);
                assert_eq!(profile, StorageProfileKind::Lightweight);
            }
            _ => panic!("expected explicit profile change command"),
        }

        // A failed save keeps the staged input and clears no existing data.
        settings.apply_profile_changed(
            &view.scope,
            Some(&view.policy.stamp()),
            Some(&view.saved_preferences),
            Err("Storage is read-only".into()),
        );
        assert_eq!(
            settings.staged_profile,
            Some(StorageProfileKind::Lightweight)
        );
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .starts_with("Preference not saved")
        );

        let mut updated = view.clone();
        updated.saved_preferences.profile = Some(StorageProfileKind::Lightweight);
        updated.cleanup_preview = Some(fixture_preview(&view.scope, &view));
        settings.apply_profile_changed(
            &view.scope,
            Some(&view.policy.stamp()),
            Some(&view.saved_preferences),
            Ok(updated),
        );
        assert!(settings.staged_profile.is_none());
        assert!(settings.view.cleanup_preview.is_none());
        assert_eq!(
            settings.notice.as_deref(),
            Some("Saved storage preference: lightweight")
        );
    }

    #[test]
    fn storage_settings_preview_is_dry_run_only_and_refusals_and_stale_results_clear_stale_state() {
        let mut view = fixture_view(None);
        let scope = view.scope.clone();
        let mut settings = Settings::new(view.clone(), false);
        let input = settings.key(key(event::KeyCode::Char('p')));
        match input {
            WorkInput::Command(WorkCommand::PreviewStorageCleanup(query)) => {
                assert_eq!(query.scope, scope);
                assert_eq!(query.expected_policy, Some(view.policy.stamp()));
            }
            _ => panic!("expected cleanup preview request"),
        }

        // A loaded dry-run preview is explicitly labelled; a failed refresh
        // never leaves an old preview visible.
        settings.apply_preview(
            &scope,
            Some(&view.policy.stamp()),
            fixture_preview(&scope, &view),
        );
        assert!(settings.view.cleanup_preview.is_some());
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("no deletion")
        );
        settings.apply_preview_failed(
            &scope,
            Some(&view.policy.stamp()),
            "snapshot expired".into(),
        );
        assert!(settings.view.cleanup_preview.is_none());
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("not loaded")
        );

        // Stale responses cannot replace state from another scope or policy.
        let mut other_scope = view.clone();
        other_scope.scope = "/tmp/other.sqlite".into();
        settings.apply_status(other_scope, None, None);
        assert_eq!(settings.view.scope, scope);
        assert!(
            settings
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("Discarded")
        );

        // Access refusal disables preview and profile selection without commands.
        view.access = StorageAccess::Unavailable;
        let mut refused = Settings::new(view, false);
        assert!(matches!(
            refused.key(key(event::KeyCode::Char('p'))),
            WorkInput::None
        ));
        assert!(
            refused
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("cleanup preview is disabled")
        );
        assert!(matches!(
            refused.key(key(event::KeyCode::Enter)),
            WorkInput::None
        ));
        assert!(refused.staged_profile.is_none());
        assert!(
            refused
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("preference saves are disabled")
        );

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| refused.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Storage settings"));
        assert!(screen.contains("preference saves are disabled"));
    }

    #[test]
    fn storage_settings_default_summary_hides_raw_internals_until_hash_details() {
        let mut view = fixture_view(None);
        view.policy.state = StorageProfileState::LegacyUnmanaged;
        view.policy.reason =
            Some("no storage profile metadata; legacy history remains unlimited".into());
        view.saved_preferences.pressure.reason = Some("saved_budget_absent".into());
        view.maintenance = StorageMaintenance {
            active: false,
            state: Some("idle"),
            cutoff_unix_ns: None,
            batches_committed: None,
            removed_observations: None,
            reason: Some("idle maintenance reason marker".into()),
        };
        let mut settings = Settings::new(view, false);
        let key = |code| event::KeyEvent::new(code, event::KeyModifiers::NONE);
        let mut terminal = Terminal::new(TestBackend::new(140, 50)).unwrap();
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        for readable in [
            "Legacy history · no managed profile",
            "Saved budget: none saved",
            "Measured:",
            "Maintenance: none running",
            "Dry run",
            "cleanup preview",
        ] {
            assert!(
                screen
                    .to_ascii_lowercase()
                    .contains(&readable.to_ascii_lowercase()),
                "missing readable summary {readable}: {screen}"
            );
        }
        for raw in [
            "legacy_unmanaged",
            "saved_budget_absent",
            "no storage profile metadata",
            "Maintenance: state idle",
            "idle maintenance reason marker",
        ] {
            assert!(
                !screen.contains(raw),
                "raw internal '{raw}' leaked on default screen: {screen}"
            );
        }

        assert!(matches!(
            settings.key(key(event::KeyCode::Char('#'))),
            WorkInput::None
        ));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let technical = terminal.backend().to_string();
        for raw in [
            "Maintenance: state idle",
            "Profile: state legacy_unmanaged",
            "Saved budget reason: saved_budget_absent",
            "no storage profile metadata",
        ] {
            assert!(
                technical.contains(raw),
                "technical details should expose sanitized diagnostic '{raw}': {technical}"
            );
        }
        assert!(matches!(
            settings.key(key(event::KeyCode::Char('#'))),
            WorkInput::None
        ));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        assert!(!terminal.backend().to_string().contains("legacy_unmanaged"));
    }
}
