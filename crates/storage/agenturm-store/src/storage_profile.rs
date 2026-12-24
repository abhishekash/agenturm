//! Typed storage profiles and compatibility rules for Agenturm V2 storage.
//!
//! Presets only describe policy. They do not delete records, move a retention
//! cutoff or change the default behavior of an existing history. Missing
//! profile metadata keeps legacy histories unlimited, and a new managed store
//! selects Balanced only when its F02 qualification is explicitly supplied.

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt::{self, Display, Formatter};

/// Version of the persisted storage profile contract.
pub const STORAGE_PROFILE_VERSION: u32 = 1;
/// Store metadata key for a persisted profile JSON record.
pub const STORAGE_PROFILE_METADATA_KEY: &str = "storage_profile";
/// User-saved preference, deliberately separate from the active maintenance policy.
pub const STORAGE_PREFERENCES_METADATA_KEY: &str = "storage_preferences";

pub const BYTES_PER_MIB: u64 = 1024 * 1024;
pub const NANOS_PER_SECOND: u64 = 1_000_000_000;
pub const NANOS_PER_HOUR: u64 = 60 * 60 * NANOS_PER_SECOND;
pub const NANOS_PER_DAY: u64 = 24 * NANOS_PER_HOUR;

const MAX_LIMIT: u64 = i64::MAX as u64;

const LIGHTWEIGHT_MAX_BYTES: u64 = 100 * BYTES_PER_MIB;
const LIGHTWEIGHT_OPERATIONS_NS: u64 = 2 * NANOS_PER_DAY;
const LIGHTWEIGHT_TELEMETRY_NS: u64 = 24 * NANOS_PER_HOUR;
const LIGHTWEIGHT_HOST_DETAIL_NS: u64 = NANOS_PER_HOUR;
const LIGHTWEIGHT_SUMMARIES_NS: u64 = 30 * NANOS_PER_DAY;
const LIGHTWEIGHT_DAILY_TOTALS_NS: u64 = 90 * NANOS_PER_DAY;

const BALANCED_MAX_BYTES: u64 = 500 * BYTES_PER_MIB;
const BALANCED_OPERATIONS_NS: u64 = 7 * NANOS_PER_DAY;
const BALANCED_TELEMETRY_NS: u64 = 72 * NANOS_PER_HOUR;
const BALANCED_HOST_DETAIL_NS: u64 = 6 * NANOS_PER_HOUR;
const BALANCED_SUMMARIES_NS: u64 = 180 * NANOS_PER_DAY;
const BALANCED_DAILY_TOTALS_NS: u64 = 365 * NANOS_PER_DAY;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageProfileKind {
    Lightweight,
    Balanced,
    Observatory,
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageCategory {
    Operations,
    Telemetry,
    HostDetail,
    Summaries,
    DailyTotals,
    SavedTasks,
    PinnedEvidence,
}

impl StorageCategory {
    pub const ALL: [Self; 7] = [
        Self::Operations,
        Self::Telemetry,
        Self::HostDetail,
        Self::Summaries,
        Self::DailyTotals,
        Self::SavedTasks,
        Self::PinnedEvidence,
    ];
    pub const PROTECTED: [Self; 2] = [Self::SavedTasks, Self::PinnedEvidence];

    /// Protected categories are never age-eligible under any profile or override.
    pub fn is_protected(self) -> bool {
        matches!(self, Self::SavedTasks | Self::PinnedEvidence)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operations => "operations",
            Self::Telemetry => "telemetry",
            Self::HostDetail => "host_detail",
            Self::Summaries => "summaries",
            Self::DailyTotals => "daily_totals",
            Self::SavedTasks => "saved_tasks",
            Self::PinnedEvidence => "pinned_evidence",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSetting {
    MaxBytes,
    Operations,
    Telemetry,
    HostDetail,
    Summaries,
    DailyTotals,
}

impl ProfileSetting {
    pub const ALL: [Self; 6] = [
        Self::MaxBytes,
        Self::Operations,
        Self::Telemetry,
        Self::HostDetail,
        Self::Summaries,
        Self::DailyTotals,
    ];

    pub fn for_category(category: StorageCategory) -> Option<Self> {
        match category {
            StorageCategory::Operations => Some(Self::Operations),
            StorageCategory::Telemetry => Some(Self::Telemetry),
            StorageCategory::HostDetail => Some(Self::HostDetail),
            StorageCategory::Summaries => Some(Self::Summaries),
            StorageCategory::DailyTotals => Some(Self::DailyTotals),
            StorageCategory::SavedTasks | StorageCategory::PinnedEvidence => None,
        }
    }

    fn field_name(self) -> &'static str {
        match self {
            Self::MaxBytes => "max bytes",
            Self::Operations => "operations age",
            Self::Telemetry => "telemetry age",
            Self::HostDetail => "host detail age",
            Self::Summaries => "summaries age",
            Self::DailyTotals => "daily totals age",
        }
    }
}

/// An explicit profile override. `Unlimited` wins over a finite preset value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitOverride {
    Unlimited,
    Limited(u64),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StorageProfileOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<LimitOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operations: Option<LimitOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<LimitOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_detail: Option<LimitOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summaries: Option<LimitOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daily_totals: Option<LimitOverride>,
}

impl StorageProfileOverrides {
    pub fn is_empty(&self) -> bool {
        ProfileSetting::ALL
            .into_iter()
            .all(|setting| self.get(setting).is_none())
    }

    pub fn get(&self, setting: ProfileSetting) -> Option<LimitOverride> {
        match setting {
            ProfileSetting::MaxBytes => self.max_bytes,
            ProfileSetting::Operations => self.operations,
            ProfileSetting::Telemetry => self.telemetry,
            ProfileSetting::HostDetail => self.host_detail,
            ProfileSetting::Summaries => self.summaries,
            ProfileSetting::DailyTotals => self.daily_totals,
        }
    }

    pub fn set(
        &mut self,
        setting: ProfileSetting,
        limit: LimitOverride,
    ) -> Result<(), StorageProfileError> {
        validate_limit(setting.field_name(), limit)?;
        match setting {
            ProfileSetting::MaxBytes => self.max_bytes = Some(limit),
            ProfileSetting::Operations => self.operations = Some(limit),
            ProfileSetting::Telemetry => self.telemetry = Some(limit),
            ProfileSetting::HostDetail => self.host_detail = Some(limit),
            ProfileSetting::Summaries => self.summaries = Some(limit),
            ProfileSetting::DailyTotals => self.daily_totals = Some(limit),
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), StorageProfileError> {
        for setting in ProfileSetting::ALL {
            if let Some(limit) = self.get(setting) {
                validate_limit(setting.field_name(), limit)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StorageProfileError {
    UnsupportedVersion(u32),
    ZeroLimit(&'static str),
    LimitExceedsRange(&'static str),
    Overflow(&'static str),
    ProtectedCategory(StorageCategory),
    Serialization(String),
}

impl Display for StorageProfileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(formatter, "unsupported storage profile version: {version}")
            }
            Self::ZeroLimit(field) => write!(formatter, "{field} must be positive"),
            Self::LimitExceedsRange(field) => {
                write!(formatter, "{field} exceeds the supported integer range")
            }
            Self::Overflow(field) => write!(formatter, "{field} conversion overflowed"),
            Self::ProtectedCategory(category) => {
                write!(
                    formatter,
                    "storage category {} is protected and cannot age",
                    category.as_str()
                )
            }
            Self::Serialization(message) => {
                write!(formatter, "storage profile serialization failed: {message}")
            }
        }
    }
}

impl std::error::Error for StorageProfileError {}

impl StorageProfileKind {
    fn max_bytes(self) -> Option<u64> {
        match self {
            Self::Lightweight => Some(LIGHTWEIGHT_MAX_BYTES),
            Self::Balanced => Some(BALANCED_MAX_BYTES),
            Self::Observatory => None,
        }
    }

    fn age_limit(self, setting: ProfileSetting) -> Option<u64> {
        match (self, setting) {
            (Self::Lightweight, ProfileSetting::Operations) => Some(LIGHTWEIGHT_OPERATIONS_NS),
            (Self::Lightweight, ProfileSetting::Telemetry) => Some(LIGHTWEIGHT_TELEMETRY_NS),
            (Self::Lightweight, ProfileSetting::HostDetail) => Some(LIGHTWEIGHT_HOST_DETAIL_NS),
            (Self::Lightweight, ProfileSetting::Summaries) => Some(LIGHTWEIGHT_SUMMARIES_NS),
            (Self::Lightweight, ProfileSetting::DailyTotals) => Some(LIGHTWEIGHT_DAILY_TOTALS_NS),
            (Self::Balanced, ProfileSetting::Operations) => Some(BALANCED_OPERATIONS_NS),
            (Self::Balanced, ProfileSetting::Telemetry) => Some(BALANCED_TELEMETRY_NS),
            (Self::Balanced, ProfileSetting::HostDetail) => Some(BALANCED_HOST_DETAIL_NS),
            (Self::Balanced, ProfileSetting::Summaries) => Some(BALANCED_SUMMARIES_NS),
            (Self::Balanced, ProfileSetting::DailyTotals) => Some(BALANCED_DAILY_TOTALS_NS),
            (Self::Observatory, _) | (_, ProfileSetting::MaxBytes) => None,
        }
    }
}

/// How an effective limit was chosen.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitOrigin {
    /// The selected profile preset supplied the value.
    Profile,
    /// An explicit persisted override supplied the value.
    Override,
    /// Missing profile metadata on an existing history stays unlimited.
    Legacy,
    /// Missing profile metadata on a new managed store stays unlimited until F02.
    Default,
    /// A protected category is never age-eligible.
    Protected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectiveLimit {
    /// `None` means unlimited. Bytes for `MaxBytes`; nanoseconds for age limits.
    pub value: Option<u64>,
    pub origin: LimitOrigin,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct EffectiveStorageProfile {
    pub version: u32,
    /// `None` for legacy histories or unqualified new managed stores.
    pub profile: Option<StorageProfileKind>,
    pub max_bytes: EffectiveLimit,
    pub operations: EffectiveLimit,
    pub telemetry: EffectiveLimit,
    pub host_detail: EffectiveLimit,
    pub summaries: EffectiveLimit,
    pub daily_totals: EffectiveLimit,
}

impl EffectiveStorageProfile {
    pub fn limit(&self, setting: ProfileSetting) -> EffectiveLimit {
        match setting {
            ProfileSetting::MaxBytes => self.max_bytes,
            ProfileSetting::Operations => self.operations,
            ProfileSetting::Telemetry => self.telemetry,
            ProfileSetting::HostDetail => self.host_detail,
            ProfileSetting::Summaries => self.summaries,
            ProfileSetting::DailyTotals => self.daily_totals,
        }
    }

    pub fn limit_for(&self, category: StorageCategory) -> EffectiveLimit {
        match ProfileSetting::for_category(category) {
            Some(setting) => self.limit(setting),
            None => EffectiveLimit {
                value: None,
                origin: LimitOrigin::Protected,
            },
        }
    }

    pub fn age_limit_ns(&self, category: StorageCategory) -> Option<u64> {
        self.limit_for(category).value
    }

    /// Whether this policy permits an age limit for the category at all.
    /// Protected categories always return `false`, regardless of profile.
    pub fn age_policy_applies(&self, category: StorageCategory) -> bool {
        !category.is_protected() && self.limit_for(category).value.is_some()
    }

    fn unlimited(profile: Option<StorageProfileKind>, origin: LimitOrigin) -> Self {
        let limit = EffectiveLimit {
            value: None,
            origin,
        };
        Self {
            version: STORAGE_PROFILE_VERSION,
            profile,
            max_bytes: limit,
            operations: limit,
            telemetry: limit,
            host_detail: limit,
            summaries: limit,
            daily_totals: limit,
        }
    }

    fn validate(&self) -> Result<(), StorageProfileError> {
        if self.version != STORAGE_PROFILE_VERSION {
            return Err(StorageProfileError::UnsupportedVersion(self.version));
        }
        if let Some(value) = self.max_bytes.value {
            validate_positive("max bytes", value)?;
        }
        for setting in ProfileSetting::ALL {
            if setting == ProfileSetting::MaxBytes {
                continue;
            }
            if let Some(value) = self.limit(setting).value {
                validate_positive(setting.field_name(), value)?;
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectiveStorageProfileRaw {
    version: u32,
    profile: Option<StorageProfileKind>,
    max_bytes: EffectiveLimit,
    operations: EffectiveLimit,
    telemetry: EffectiveLimit,
    host_detail: EffectiveLimit,
    summaries: EffectiveLimit,
    daily_totals: EffectiveLimit,
}

impl<'de> Deserialize<'de> for EffectiveStorageProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = EffectiveStorageProfileRaw::deserialize(deserializer)?;
        let profile = Self {
            version: raw.version,
            profile: raw.profile,
            max_bytes: raw.max_bytes,
            operations: raw.operations,
            telemetry: raw.telemetry,
            host_detail: raw.host_detail,
            summaries: raw.summaries,
            daily_totals: raw.daily_totals,
        };
        profile
            .validate()
            .map_err(<D::Error as serde::de::Error>::custom)?;
        Ok(profile)
    }
}

/// Whether a missing metadata record belongs to existing history or to a newly
/// created managed store. Balanced is permitted only for the latter after F02
/// qualification; `false` keeps the current unlimited behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoreLifecycle {
    ExistingHistory,
    NewManagedStore { balanced_qualified: bool },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StorageProfile {
    version: u32,
    profile: StorageProfileKind,
    overrides: StorageProfileOverrides,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageProfileRaw {
    version: u32,
    profile: StorageProfileKind,
    #[serde(default)]
    overrides: StorageProfileOverrides,
}

impl<'de> Deserialize<'de> for StorageProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = StorageProfileRaw::deserialize(deserializer)?;
        Self::from_parts(raw.version, raw.profile, raw.overrides)
            .map_err(<D::Error as serde::de::Error>::custom)
    }
}

impl StorageProfile {
    pub fn preset(profile: StorageProfileKind) -> Self {
        Self {
            version: STORAGE_PROFILE_VERSION,
            profile,
            overrides: StorageProfileOverrides::default(),
        }
    }

    pub fn lightweight() -> Self {
        Self::preset(StorageProfileKind::Lightweight)
    }

    pub fn balanced() -> Self {
        Self::preset(StorageProfileKind::Balanced)
    }

    pub fn observatory() -> Self {
        Self::preset(StorageProfileKind::Observatory)
    }

    pub fn new(
        profile: StorageProfileKind,
        overrides: StorageProfileOverrides,
    ) -> Result<Self, StorageProfileError> {
        Self::from_parts(STORAGE_PROFILE_VERSION, profile, overrides)
    }

    fn from_parts(
        version: u32,
        profile: StorageProfileKind,
        overrides: StorageProfileOverrides,
    ) -> Result<Self, StorageProfileError> {
        if version != STORAGE_PROFILE_VERSION {
            return Err(StorageProfileError::UnsupportedVersion(version));
        }
        overrides.validate()?;
        Ok(Self {
            version,
            profile,
            overrides,
        })
    }

    pub fn validate(&self) -> Result<(), StorageProfileError> {
        Self::from_parts(self.version, self.profile, self.overrides).map(|_| ())
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn profile(&self) -> StorageProfileKind {
        self.profile
    }

    pub fn overrides(&self) -> &StorageProfileOverrides {
        &self.overrides
    }

    pub fn with_overrides(
        mut self,
        overrides: StorageProfileOverrides,
    ) -> Result<Self, StorageProfileError> {
        overrides.validate()?;
        self.overrides = overrides;
        Ok(self)
    }

    pub fn with_override(
        mut self,
        setting: ProfileSetting,
        limit: LimitOverride,
    ) -> Result<Self, StorageProfileError> {
        self.overrides.set(setting, limit)?;
        Ok(self)
    }

    pub fn with_age_override(
        self,
        category: StorageCategory,
        limit: LimitOverride,
    ) -> Result<Self, StorageProfileError> {
        let setting = ProfileSetting::for_category(category)
            .ok_or(StorageProfileError::ProtectedCategory(category))?;
        self.with_override(setting, limit)
    }

    pub fn to_json(&self) -> Result<String, StorageProfileError> {
        serde_json::to_string_pretty(self)
            .map_err(|error| StorageProfileError::Serialization(error.to_string()))
    }

    pub fn from_json(encoded: &str) -> Result<Self, StorageProfileError> {
        let raw: StorageProfileRaw = serde_json::from_str(encoded)
            .map_err(|error| StorageProfileError::Serialization(error.to_string()))?;
        Self::from_parts(raw.version, raw.profile, raw.overrides)
    }

    pub fn effective(&self) -> EffectiveStorageProfile {
        let resolve = |setting: ProfileSetting| {
            resolve_limit(self.profile.age_limit(setting), self.overrides.get(setting))
        };
        EffectiveStorageProfile {
            version: self.version,
            profile: Some(self.profile),
            max_bytes: resolve_limit(self.profile.max_bytes(), self.overrides.max_bytes),
            operations: resolve(ProfileSetting::Operations),
            telemetry: resolve(ProfileSetting::Telemetry),
            host_detail: resolve(ProfileSetting::HostDetail),
            summaries: resolve(ProfileSetting::Summaries),
            daily_totals: resolve(ProfileSetting::DailyTotals),
        }
    }

    /// Resolve optional persisted metadata according to storage lifecycle.
    /// Present metadata is validated explicitly; absent metadata is unlimited.
    pub fn resolve_metadata(
        metadata: Option<&str>,
        lifecycle: StoreLifecycle,
    ) -> Result<EffectiveStorageProfile, StorageProfileError> {
        match metadata {
            Some(encoded) => Ok(Self::from_json(encoded)?.effective()),
            None => Ok(match lifecycle {
                StoreLifecycle::ExistingHistory => {
                    EffectiveStorageProfile::unlimited(None, LimitOrigin::Legacy)
                }
                StoreLifecycle::NewManagedStore {
                    balanced_qualified: false,
                } => EffectiveStorageProfile::unlimited(None, LimitOrigin::Default),
                StoreLifecycle::NewManagedStore {
                    balanced_qualified: true,
                } => Self::balanced().effective(),
            }),
        }
    }
}

fn resolve_limit(preset: Option<u64>, explicit: Option<LimitOverride>) -> EffectiveLimit {
    match explicit {
        Some(LimitOverride::Limited(value)) => EffectiveLimit {
            value: Some(value),
            origin: LimitOrigin::Override,
        },
        Some(LimitOverride::Unlimited) => EffectiveLimit {
            value: None,
            origin: LimitOrigin::Override,
        },
        None => EffectiveLimit {
            value: preset,
            origin: LimitOrigin::Profile,
        },
    }
}

fn validate_limit(field: &'static str, limit: LimitOverride) -> Result<(), StorageProfileError> {
    match limit {
        LimitOverride::Unlimited => Ok(()),
        LimitOverride::Limited(value) => validate_positive(field, value),
    }
}

fn validate_positive(field: &'static str, value: u64) -> Result<(), StorageProfileError> {
    if value == 0 {
        return Err(StorageProfileError::ZeroLimit(field));
    }
    if value > MAX_LIMIT {
        return Err(StorageProfileError::LimitExceedsRange(field));
    }
    Ok(())
}

/// Converts a positive MiB count into bytes using checked arithmetic.
pub fn checked_bytes_from_mib(mib: u64) -> Result<u64, StorageProfileError> {
    let bytes = mib
        .checked_mul(BYTES_PER_MIB)
        .ok_or(StorageProfileError::Overflow("max bytes"))?;
    validate_positive("max bytes", bytes)?;
    Ok(bytes)
}

/// Converts a positive day count into nanoseconds using checked arithmetic.
pub fn checked_age_from_days(days: u64) -> Result<u64, StorageProfileError> {
    let nanos = days
        .checked_mul(NANOS_PER_DAY)
        .ok_or(StorageProfileError::Overflow("age"))?;
    validate_positive("age", nanos)?;
    Ok(nanos)
}

/// Converts a positive hour count into nanoseconds using checked arithmetic.
pub fn checked_age_from_hours(hours: u64) -> Result<u64, StorageProfileError> {
    let nanos = hours
        .checked_mul(NANOS_PER_HOUR)
        .ok_or(StorageProfileError::Overflow("age"))?;
    validate_positive("age", nanos)?;
    Ok(nanos)
}

/// Converts a storage limit to the signed SQLite integer range.
pub fn checked_sqlite_integer(value: u64) -> Result<i64, StorageProfileError> {
    i64::try_from(value).map_err(|_| StorageProfileError::LimitExceedsRange("storage limit"))
}
