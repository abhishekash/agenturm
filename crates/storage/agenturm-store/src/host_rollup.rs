//! Bounded hourly host gauges with explicit source and local-hour identity.
//!
//! Only additive gauges with stable units are folded here. CPU tick fields are
//! cumulative counters (and can reset at boot), so this module intentionally
//! does not sum or reinterpret them.

#![allow(dead_code)]

use super::rollup_bucket::{
    CoverageReason, RollupCoverage, RollupError, TimeBucket, TimeBucketSeries,
    raw_history_watermark,
};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::{HostSample, is_host_source};
use rusqlite::Transaction;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_HOST_ROLLUP_DETAILS: usize = 16_384;
const MAX_HOST_ROLLUP_IDENTITIES: usize = 16_384;
const MAX_ROLLUP_STATE_BYTES: usize = 16 * 1024 * 1024;
const HOST_ROLLUP_SCHEMA_VERSION: i64 = 1;

/// Isolated E06 fragment. The orchestrator owns composition and v3 shape
/// validation; this module exposes no shared schema or open-path changes.
pub const SCHEMA_FRAGMENT: &str = r#"
CREATE TABLE agenturm_e06_host_rollups (
    source_id TEXT NOT NULL CHECK(length(source_id) BETWEEN 1 AND 128),
    timezone_id TEXT NOT NULL CHECK(length(timezone_id) BETWEEN 1 AND 128),
    local_label TEXT NOT NULL CHECK(length(local_label) BETWEEN 1 AND 64),
    bucket_start_unix_ns INTEGER NOT NULL CHECK(bucket_start_unix_ns >= 0),
    bucket_end_unix_ns INTEGER NOT NULL CHECK(bucket_end_unix_ns > bucket_start_unix_ns),
    history_sequence INTEGER NOT NULL CHECK(history_sequence >= 0),
    schema_version INTEGER NOT NULL CHECK(schema_version = 1),
    coverage_complete INTEGER NOT NULL CHECK(coverage_complete IN (0, 1)),
    details_expired INTEGER NOT NULL CHECK(details_expired >= 0),
    state_json TEXT NOT NULL
        CHECK(json_valid(state_json) AND length(CAST(state_json AS BLOB)) <= 16777216),
    PRIMARY KEY (
        source_id, timezone_id, local_label,
        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
    )
) WITHOUT ROWID;

CREATE INDEX agenturm_e06_host_rollups_by_watermark
    ON agenturm_e06_host_rollups (
        source_id, timezone_id, local_label,
        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence DESC
    );
"#;
pub const HOST_ROLLUP_SCHEMA_FRAGMENT: &str = SCHEMA_FRAGMENT;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum HostMetric {
    Load1mMilli,
    Load5mMilli,
    Load15mMilli,
    MemoryTotalBytes,
    MemoryAvailableBytes,
}

impl HostMetric {
    pub const ALL: [Self; 5] = [
        Self::Load1mMilli,
        Self::Load5mMilli,
        Self::Load15mMilli,
        Self::MemoryTotalBytes,
        Self::MemoryAvailableBytes,
    ];

    pub const fn unit(self) -> &'static str {
        match self {
            Self::Load1mMilli | Self::Load5mMilli | Self::Load15mMilli => "milli-load",
            Self::MemoryTotalBytes | Self::MemoryAvailableBytes => "bytes",
        }
    }

    fn value(self, sample: &HostSample) -> Option<u64> {
        match self {
            Self::Load1mMilli => sample.load_1m_milli,
            Self::Load5mMilli => sample.load_5m_milli,
            Self::Load15mMilli => sample.load_15m_milli,
            Self::MemoryTotalBytes => sample.memory_total_bytes,
            Self::MemoryAvailableBytes => sample.memory_available_bytes,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostSampleRecord {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub sample: HostSample,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct MetricAccumulator {
    unit: String,
    sample_count: usize,
    min: Option<u64>,
    max: Option<u64>,
    sum: Option<u128>,
}

impl MetricAccumulator {
    fn add(&mut self, metric: HostMetric, value: u64) {
        self.unit = metric.unit().to_owned();
        self.sample_count = self.sample_count.saturating_add(1);
        self.min = Some(self.min.map_or(value, |current| current.min(value)));
        self.max = Some(self.max.map_or(value, |current| current.max(value)));
        self.sum = Some(self.sum.unwrap_or_default() + u128::from(value));
    }

    fn absorb(&mut self, other: &Self) {
        if self.unit.is_empty() {
            self.unit.clone_from(&other.unit);
        }
        self.sample_count = self.sample_count.saturating_add(other.sample_count);
        if let Some(value) = other.min {
            self.min = Some(self.min.map_or(value, |current| current.min(value)));
        }
        if let Some(value) = other.max {
            self.max = Some(self.max.map_or(value, |current| current.max(value)));
        }
        if let Some(value) = other.sum {
            self.sum = Some(self.sum.unwrap_or_default() + value);
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct HostAccumulator {
    sample_count: usize,
    metrics: BTreeMap<HostMetric, MetricAccumulator>,
}

impl HostAccumulator {
    fn add(&mut self, record: &HostSampleRecord) {
        self.sample_count = self.sample_count.saturating_add(1);
        for metric in HostMetric::ALL {
            if let Some(value) = metric.value(&record.sample) {
                self.metrics.entry(metric).or_default().add(metric, value);
            }
        }
    }

    fn absorb(&mut self, other: &Self) {
        self.sample_count = self.sample_count.saturating_add(other.sample_count);
        for (metric, values) in &other.metrics {
            self.metrics.entry(*metric).or_default().absorb(values);
        }
    }

    fn public(&self) -> Vec<HostMetricAggregate> {
        HostMetric::ALL
            .into_iter()
            .map(|metric| {
                let values = self.metrics.get(&metric).cloned().unwrap_or_default();
                HostMetricAggregate {
                    metric,
                    unit: if values.unit.is_empty() {
                        metric.unit().to_owned()
                    } else {
                        values.unit
                    },
                    sample_count: values.sample_count,
                    min: values.min,
                    max: values.max,
                    sum: values.sum.map(|value| value.to_string()),
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostMetricAggregate {
    pub metric: HostMetric,
    pub unit: String,
    /// Number of samples that actually supplied this metric, not all host rows.
    pub sample_count: usize,
    pub min: Option<u64>,
    pub max: Option<u64>,
    /// Exact decimal sum, absent when the metric was unknown in every sample.
    pub sum: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostBucketRollup {
    pub source_id: String,
    pub bucket: TimeBucket,
    pub sample_count: usize,
    pub metrics: Vec<HostMetricAggregate>,
    pub coverage: RollupCoverage,
}

#[derive(Clone, Debug)]
pub struct HostRollupUpdate {
    pub source_id: String,
    pub bucket: TimeBucket,
    pub history_sequence: i64,
    pub record: HostSampleRecord,
}

#[derive(Clone, Debug)]
pub struct HostRollupQuery {
    pub source_id: String,
    pub timezone_id: String,
    pub buckets: Vec<TimeBucket>,
}

impl HostRollupQuery {
    pub fn new(
        source_id: impl Into<String>,
        timezone_id: impl Into<String>,
        buckets: Vec<TimeBucket>,
    ) -> Result<Self, &'static str> {
        let query = Self {
            source_id: source_id.into(),
            timezone_id: timezone_id.into(),
            buckets,
        };
        query.validate()?;
        Ok(query)
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.source_id.is_empty()
            || self.source_id.len() > 128
            || !is_host_source(&self.source_id)
        {
            return Err("host rollup source is invalid");
        }
        TimeBucketSeries::new(self.timezone_id.clone(), self.buckets.clone())?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostBucketAvailability {
    Available,
    Partial,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostBucketRead {
    pub bucket: TimeBucket,
    pub availability: HostBucketAvailability,
    pub totals: Option<HostBucketRollup>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostRollupPage {
    pub snapshot: ReadSnapshot,
    pub buckets: Vec<HostBucketRead>,
}

/// One source/hour rollup. Corrections replace and recompute retained details;
/// a correction to expired detail is labelled unverifiable instead of being
/// added on top of a possibly stale total.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HostRollup {
    source_id: String,
    bucket: TimeBucket,
    details: BTreeMap<String, HostSampleRecord>,
    #[serde(default)]
    tombstones: BTreeMap<String, HostSampleRecord>,
    // Missing in older serialized state: fail closed rather than allowing a
    // replay whose removal revision was not retained to re-enter the bucket.
    #[serde(default)]
    tombstone_index_complete: bool,
    expired_keys: BTreeMap<String, u32>,
    expired_index_complete: bool,
    folded: HostAccumulator,
    coverage: RollupCoverage,
}

impl HostRollup {
    pub fn new(source_id: impl Into<String>, bucket: TimeBucket) -> Result<Self, &'static str> {
        let source_id = source_id.into();
        bucket.validate()?;
        if source_id.is_empty() || source_id.len() > 128 || !is_host_source(&source_id) {
            return Err("host rollup source is invalid");
        }
        Ok(Self {
            source_id,
            bucket,
            details: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            tombstone_index_complete: true,
            expired_keys: BTreeMap::new(),
            expired_index_complete: true,
            folded: HostAccumulator::default(),
            coverage: RollupCoverage::complete(),
        })
    }

    pub fn apply(&mut self, record: HostSampleRecord) -> Result<bool, &'static str> {
        validate_record(&record)?;
        let key = record_key(&record.source_id, &record.event_id);
        if let Some(current) = self.details.get(&key) {
            if record.revision < current.revision {
                return Ok(false);
            }
            if record.revision == current.revision {
                if record == *current {
                    return Ok(false);
                }
                return Err("host event revision conflicts with retained contribution");
            }
            if record.source_id == self.source_id
                && self.bucket.contains(record.observed_at_unix_ns)
            {
                self.tombstones.remove(&key);
                self.details.insert(key, record);
            } else {
                self.details.remove(&key);
                self.remember_tombstone(key, record);
            }
            self.coverage.details_retained = self.details.len();
            return Ok(true);
        }
        if let Some(current) = self.tombstones.get(&key) {
            if record.revision < current.revision {
                return Ok(false);
            }
            if record.revision == current.revision {
                if record == *current {
                    return Ok(false);
                }
                return Err("host event revision conflicts with removed contribution");
            }
            if record.source_id == self.source_id
                && self.bucket.contains(record.observed_at_unix_ns)
            {
                if self.details.len() >= MAX_HOST_ROLLUP_DETAILS {
                    return Err("host rollup detail limit exceeded");
                }
                self.tombstones.remove(&key);
                self.details.insert(key, record);
            } else {
                self.tombstones.insert(key, record);
            }
            self.coverage.details_retained = self.details.len();
            return Ok(true);
        }
        if let Some(expired_revision) = self.expired_keys.get(&key) {
            if record.revision <= *expired_revision {
                return Ok(false);
            }
            self.coverage
                .mark_partial(CoverageReason::UnverifiableCorrection);
            return Ok(false);
        }
        if (!self.expired_index_complete && self.coverage.details_expired > 0)
            || !self.tombstone_index_complete
        {
            self.coverage
                .mark_partial(CoverageReason::UnverifiableCorrection);
            return Ok(false);
        }
        if record.source_id != self.source_id || !self.bucket.contains(record.observed_at_unix_ns) {
            return Ok(false);
        }
        if self.details.len() >= MAX_HOST_ROLLUP_DETAILS {
            return Err("host rollup detail limit exceeded");
        }
        self.details.insert(key, record);
        self.coverage.details_retained = self.details.len();
        Ok(true)
    }

    /// Apply a correction whose earlier revision already folded in one of the
    /// event's previous target buckets. Such a correction cannot contribute to
    /// any target without risking a second contribution alongside folded
    /// evidence, so it only checks indexed revision state and marks coverage
    /// unverifiable. In particular, a tombstone is preserved and never
    /// resurrected into a detail row.
    pub fn apply_expired_correction(
        &mut self,
        record: HostSampleRecord,
    ) -> Result<bool, &'static str> {
        validate_record(&record)?;
        let key = record_key(&record.source_id, &record.event_id);
        if let Some(current) = self.details.get(&key) {
            if record.revision < current.revision {
                return Ok(false);
            }
            if record.revision == current.revision {
                if record == *current {
                    return Ok(false);
                }
                return Err("host event revision conflicts with retained contribution");
            }
            return Ok(self.mark_unverifiable_correction());
        }
        if let Some(current) = self.tombstones.get(&key) {
            if record.revision < current.revision {
                return Ok(false);
            }
            if record.revision == current.revision {
                if record == *current {
                    return Ok(false);
                }
                return Err("host event revision conflicts with removed contribution");
            }
            // A tombstone stores a record outside this bucket and cannot be
            // replaced by this in-bucket correction without violating that
            // invariant. The advanced locator revision prevents a stale
            // replay from reaching this path.
            return Ok(self.mark_unverifiable_correction());
        }
        if let Some(expired_revision) = self.expired_keys.get(&key) {
            if record.revision <= *expired_revision {
                return Ok(false);
            }
            return Ok(self.mark_unverifiable_correction());
        }
        if (!self.expired_index_complete && self.coverage.details_expired > 0)
            || !self.tombstone_index_complete
        {
            return Ok(self.mark_unverifiable_correction());
        }
        Ok(self.mark_unverifiable_correction())
    }

    /// Fold the strictly expired prefix exactly once while retaining only a
    /// bounded identity/revision index for late-correction detection.
    pub fn expire_details_before(&mut self, cutoff_unix_ns: u64) {
        let expired: Vec<_> = self
            .details
            .iter()
            .filter(|(_, row)| row.observed_at_unix_ns < cutoff_unix_ns)
            .map(|(key, row)| (key.clone(), row.clone()))
            .collect();
        for (key, row) in expired {
            self.folded.add(&row);
            self.coverage.details_expired = self.coverage.details_expired.saturating_add(1);
            if self.expired_keys.len() < MAX_HOST_ROLLUP_IDENTITIES {
                self.expired_keys.insert(key.clone(), row.revision);
            } else {
                self.expired_index_complete = false;
            }
            self.details.remove(&key);
        }
        self.coverage.details_retained = self.details.len();
    }

    pub fn query(&self) -> HostBucketRollup {
        let mut totals = self.folded.clone();
        let mut detail = HostAccumulator::default();
        for row in self.details.values() {
            detail.add(row);
        }
        totals.absorb(&detail);
        let mut coverage = self.coverage.clone();
        coverage.details_retained = self.details.len();
        HostBucketRollup {
            source_id: self.source_id.clone(),
            bucket: self.bucket.clone(),
            sample_count: totals.sample_count,
            metrics: totals.public(),
            coverage,
        }
    }

    fn mark_unverifiable_correction(&mut self) -> bool {
        let already_partial = self
            .coverage
            .partial_reasons
            .contains(&CoverageReason::UnverifiableCorrection);
        self.coverage
            .mark_partial(CoverageReason::UnverifiableCorrection);
        !already_partial
    }

    fn remember_tombstone(&mut self, key: String, record: HostSampleRecord) {
        if self.tombstones.contains_key(&key) || self.tombstones.len() < MAX_HOST_ROLLUP_IDENTITIES
        {
            self.tombstones.insert(key, record);
        } else {
            self.tombstone_index_complete = false;
        }
    }

    fn has_expired_contribution(&self, source_id: &str, event_id: &str) -> bool {
        let key = record_key(source_id, event_id);
        self.expired_keys.contains_key(&key)
            || (!self.expired_index_complete && self.coverage.details_expired > 0)
    }
}

fn validate_record(record: &HostSampleRecord) -> Result<(), &'static str> {
    if record.source_id.is_empty()
        || record.source_id.len() > 128
        || !is_host_source(&record.source_id)
        || record.event_id.is_empty()
        || record.event_id.len() > 512
        || record.event_id.bytes().any(|byte| byte.is_ascii_control())
        || record.observed_at_unix_ns == 0
        || record.observed_at_unix_ns > i64::MAX as u64
        || !record.sample.is_valid()
    {
        return Err("host rollup sample is invalid");
    }
    Ok(())
}

fn record_key(source_id: &str, event_id: &str) -> String {
    format!("{source_id}\0{event_id}")
}

/// Install this module's fragment on a synthetic test connection. Composition
/// and exact v3 inventory validation remain orchestrator-owned.
pub fn install_host_rollup_schema(connection: &Connection) -> Result<(), RollupError> {
    connection
        .execute_batch(HOST_ROLLUP_SCHEMA_FRAGMENT)
        .map_err(|error| error.to_string())
}

/// Caller-owned transaction mutation. Contribution identity and revision state
/// are persisted with the bucket version, making replays idempotent.
pub(crate) fn apply_host_rollup_in(
    tx: &Transaction<'_>,
    update: &HostRollupUpdate,
) -> Result<(), RollupError> {
    validate_storage_arguments(&update.source_id, &update.bucket, update.history_sequence)?;
    let current = load_latest_host_state(tx, &update.source_id, &update.bucket, None)?;
    let mut rollup = match current {
        Some((latest_sequence, state)) => {
            if update.history_sequence < latest_sequence {
                return Err("host rollup watermark regressed".into());
            }
            state
        }
        None => HostRollup::new(&update.source_id, update.bucket.clone()).map_err(str::to_owned)?,
    };
    let before_state =
        serde_json::to_string(&rollup).map_err(|_| "host rollup serialization failed")?;
    let contribution_changed = rollup.apply(update.record.clone()).map_err(str::to_owned)?;
    let after_state =
        serde_json::to_string(&rollup).map_err(|_| "host rollup serialization failed")?;
    if contribution_changed || before_state != after_state {
        store_host_state(tx, &rollup, update.history_sequence)?;
    }
    Ok(())
}

/// No-contribution correction path for buckets whose earlier revision has
/// already folded in at least one previous target bucket.
pub(crate) fn apply_expired_host_rollup_correction_in(
    tx: &Transaction<'_>,
    update: &HostRollupUpdate,
) -> Result<(), RollupError> {
    validate_storage_arguments(&update.source_id, &update.bucket, update.history_sequence)?;
    let current = load_latest_host_state(tx, &update.source_id, &update.bucket, None)?;
    let mut rollup = match current {
        Some((latest_sequence, state)) => {
            if update.history_sequence < latest_sequence {
                return Err("host rollup watermark regressed".into());
            }
            state
        }
        None => HostRollup::new(&update.source_id, update.bucket.clone()).map_err(str::to_owned)?,
    };
    let before_state =
        serde_json::to_string(&rollup).map_err(|_| "host rollup serialization failed")?;
    let contribution_changed = rollup
        .apply_expired_correction(update.record.clone())
        .map_err(str::to_owned)?;
    let after_state =
        serde_json::to_string(&rollup).map_err(|_| "host rollup serialization failed")?;
    if contribution_changed || before_state != after_state {
        store_host_state(tx, &rollup, update.history_sequence)?;
    }
    Ok(())
}

/// Whether this target bucket may already have folded an earlier revision of
/// the event. Admission uses this before extending a moved correction into a
/// new bucket so folded totals are not counted a second time.
pub(crate) fn host_rollup_target_expired_in(
    tx: &Transaction<'_>,
    source_id: &str,
    bucket: &TimeBucket,
    event_id: &str,
) -> Result<bool, RollupError> {
    let Some((_, state)) = load_latest_host_state(tx, source_id, bucket, None)? else {
        return Ok(false);
    };
    Ok(state.has_expired_contribution(source_id, event_id))
}

/// Read only the requested source and bounded buckets at a pinned snapshot.
/// Missing historical versions are reported as unavailable, never replaced by
/// a current bucket value.
pub(crate) fn query_host_rollups_in(
    tx: &Transaction<'_>,
    query: &HostRollupQuery,
    snapshot: ReadSnapshot,
) -> Result<HostRollupPage, RollupError> {
    query.validate().map_err(str::to_owned)?;
    let watermark = raw_history_watermark(tx, snapshot.watermark())?;
    let mut buckets = Vec::with_capacity(query.buckets.len());
    for bucket in &query.buckets {
        let Some((_, state)) =
            load_latest_host_state(tx, &query.source_id, bucket, Some(watermark))?
        else {
            buckets.push(HostBucketRead {
                bucket: bucket.clone(),
                availability: HostBucketAvailability::Unavailable,
                totals: None,
            });
            continue;
        };
        validate_stored_host_state(&state, &query.source_id, bucket)?;
        let totals = state.query();
        let availability = if totals.coverage.complete {
            HostBucketAvailability::Available
        } else {
            HostBucketAvailability::Partial
        };
        buckets.push(HostBucketRead {
            bucket: bucket.clone(),
            availability,
            totals: Some(totals),
        });
    }
    Ok(HostRollupPage { snapshot, buckets })
}

/// Fold detail rows before retention deletion. The caller supplies and owns
/// the surrounding transaction and sequence allocation.
pub fn expire_host_rollup_details_in(
    tx: &Transaction<'_>,
    source_id: &str,
    bucket: &TimeBucket,
    history_sequence: i64,
    cutoff_unix_ns: u64,
) -> Result<usize, RollupError> {
    validate_storage_arguments(source_id, bucket, history_sequence)?;
    if cutoff_unix_ns > i64::MAX as u64 {
        return Err("host rollup expiry cutoff is invalid".into());
    }
    let Some((latest_sequence, mut state)) = load_latest_host_state(tx, source_id, bucket, None)?
    else {
        return Ok(0);
    };
    if history_sequence < latest_sequence {
        return Err("host rollup watermark regressed".into());
    }
    let before = state.coverage.details_expired;
    state.expire_details_before(cutoff_unix_ns);
    let expired = state.coverage.details_expired.saturating_sub(before);
    if expired > 0 {
        store_host_state(tx, &state, history_sequence)?;
    }
    Ok(expired)
}

pub fn mark_host_rollup_partial_in(
    tx: &Transaction<'_>,
    source_id: &str,
    bucket: &TimeBucket,
    history_sequence: i64,
    reason: CoverageReason,
) -> Result<bool, RollupError> {
    validate_storage_arguments(source_id, bucket, history_sequence)?;
    let Some((latest_sequence, mut state)) = load_latest_host_state(tx, source_id, bucket, None)?
    else {
        return Ok(false);
    };
    if history_sequence < latest_sequence {
        return Err("host rollup watermark regressed".into());
    }
    let was_complete = state.coverage.complete;
    let already_marked = state.coverage.partial_reasons.contains(&reason);
    state.coverage.mark_partial(reason);
    if was_complete || !already_marked {
        store_host_state(tx, &state, history_sequence)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct HostBucketCursor {
    pub source_id: String,
    pub timezone_id: String,
    pub local_label: String,
    pub bucket_start_unix_ns: i64,
    pub bucket_end_unix_ns: i64,
}

impl HostBucketCursor {
    pub(crate) fn from_bucket(source_id: &str, bucket: &TimeBucket) -> Result<Self, RollupError> {
        let start = i64::try_from(bucket.start_unix_ns())
            .map_err(|_| "host rollup bucket start exceeds SQLite INTEGER".to_owned())?;
        let end = i64::try_from(bucket.end_unix_ns())
            .map_err(|_| "host rollup bucket end exceeds SQLite INTEGER".to_owned())?;
        Ok(Self {
            source_id: source_id.to_owned(),
            timezone_id: bucket.timezone_id().to_owned(),
            local_label: bucket.local_label().to_owned(),
            bucket_start_unix_ns: start,
            bucket_end_unix_ns: end,
        })
    }
}

/// List one bounded page of persisted host buckets in primary-key order
/// starting strictly after `cursor`.
pub(crate) fn list_host_rollup_buckets_batch_in(
    tx: &Transaction<'_>,
    cursor: Option<&HostBucketCursor>,
    limit: usize,
) -> Result<Vec<(String, TimeBucket)>, RollupError> {
    if limit == 0 {
        return Err("host rollup bucket page limit must be positive".into());
    }
    let limit = i64::try_from(limit).map_err(|_| "host rollup bucket page limit is invalid")?;
    let cursor_source = cursor.map(|value| value.source_id.as_str());
    let cursor_timezone = cursor.map(|value| value.timezone_id.as_str());
    let cursor_label = cursor.map(|value| value.local_label.as_str());
    let cursor_start = cursor.map(|value| value.bucket_start_unix_ns);
    let cursor_end = cursor.map(|value| value.bucket_end_unix_ns);
    let mut statement = tx
        .prepare(
            "SELECT source_id, timezone_id, local_label,
                    bucket_start_unix_ns, bucket_end_unix_ns
             FROM agenturm_e06_host_rollups
             WHERE (?1 IS NULL OR
                    (source_id, timezone_id, local_label,
                     bucket_start_unix_ns, bucket_end_unix_ns)
                    > (?2, ?3, ?4, ?5, ?6))
             GROUP BY source_id, timezone_id, local_label,
                      bucket_start_unix_ns, bucket_end_unix_ns
             ORDER BY source_id, timezone_id, local_label,
                      bucket_start_unix_ns, bucket_end_unix_ns
             LIMIT ?7",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(
            params![
                cursor_source,
                cursor_source,
                cursor_timezone,
                cursor_label,
                cursor_start,
                cursor_end,
                limit
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .map_err(|error| error.to_string())?;
    let mut buckets = Vec::new();
    for row in rows {
        let (source_id, timezone_id, local_label, start, end) =
            row.map_err(|error| error.to_string())?;
        let start = u64::try_from(start).map_err(|_| "host rollup bucket start is invalid")?;
        let end = u64::try_from(end).map_err(|_| "host rollup bucket end is invalid")?;
        buckets.push((
            source_id,
            TimeBucket::new(timezone_id, local_label, start, end).map_err(str::to_owned)?,
        ));
    }
    Ok(buckets)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct HostRollupVersionCursor {
    pub source_id: String,
    pub timezone_id: String,
    pub local_label: String,
    pub bucket_start_unix_ns: i64,
    pub bucket_end_unix_ns: i64,
    pub history_sequence: i64,
}

/// Drop one bounded page of superseded host rollup versions.
pub(crate) fn cleanup_host_rollup_versions_batch_in(
    tx: &Transaction<'_>,
    raw_floor: i64,
    cursor: Option<&HostRollupVersionCursor>,
    limit: usize,
) -> Result<(Option<HostRollupVersionCursor>, bool, usize), RollupError> {
    if limit == 0 {
        return Err("host rollup version cleanup limit must be positive".into());
    }
    let limit = i64::try_from(limit).map_err(|_| "host rollup version cleanup limit is invalid")?;
    let cursor_source = cursor.map(|value| value.source_id.as_str());
    let cursor_timezone = cursor.map(|value| value.timezone_id.as_str());
    let cursor_label = cursor.map(|value| value.local_label.as_str());
    let cursor_start = cursor.map(|value| value.bucket_start_unix_ns);
    let cursor_end = cursor.map(|value| value.bucket_end_unix_ns);
    let cursor_sequence = cursor.map(|value| value.history_sequence);
    let rows = {
        let mut statement = tx
            .prepare(
                "SELECT source_id, timezone_id, local_label,
                        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
                 FROM agenturm_e06_host_rollups
                 WHERE (?1 IS NULL OR
                        (source_id, timezone_id, local_label,
                         bucket_start_unix_ns, bucket_end_unix_ns, history_sequence)
                        > (?2, ?3, ?4, ?5, ?6, ?7))
                 ORDER BY source_id, timezone_id, local_label,
                          bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
                 LIMIT ?8",
            )
            .map_err(|error| error.to_string())?;
        let mapped = statement
            .query_map(
                params![
                    cursor_source,
                    cursor_source,
                    cursor_timezone,
                    cursor_label,
                    cursor_start,
                    cursor_end,
                    cursor_sequence,
                    limit
                ],
                |row| {
                    Ok(HostRollupVersionCursor {
                        source_id: row.get(0)?,
                        timezone_id: row.get(1)?,
                        local_label: row.get(2)?,
                        bucket_start_unix_ns: row.get(3)?,
                        bucket_end_unix_ns: row.get(4)?,
                        history_sequence: row.get(5)?,
                    })
                },
            )
            .map_err(|error| error.to_string())?;
        let mut collected = Vec::new();
        for row in mapped {
            collected.push(row.map_err(|error| error.to_string())?);
        }
        collected
    };
    let selected = rows.len();
    let exhausted = selected < limit as usize;
    let mut last = None;
    for row in rows {
        let latest: i64 = tx
            .query_row(
                "SELECT MAX(history_sequence) FROM agenturm_e06_host_rollups
                 WHERE source_id = ?1 AND timezone_id = ?2 AND local_label = ?3
                   AND bucket_start_unix_ns = ?4 AND bucket_end_unix_ns = ?5",
                params![
                    row.source_id,
                    row.timezone_id,
                    row.local_label,
                    row.bucket_start_unix_ns,
                    row.bucket_end_unix_ns
                ],
                |result| result.get(0),
            )
            .map_err(|error| error.to_string())?;
        if row.history_sequence < raw_floor && row.history_sequence < latest {
            tx.execute(
                "DELETE FROM agenturm_e06_host_rollups
                 WHERE source_id = ?1 AND timezone_id = ?2 AND local_label = ?3
                   AND bucket_start_unix_ns = ?4 AND bucket_end_unix_ns = ?5
                   AND history_sequence = ?6",
                params![
                    row.source_id,
                    row.timezone_id,
                    row.local_label,
                    row.bucket_start_unix_ns,
                    row.bucket_end_unix_ns,
                    row.history_sequence
                ],
            )
            .map_err(|error| error.to_string())?;
        }
        last = Some(row);
    }
    Ok((last, exhausted, selected))
}

const HOST_LOCATOR_KEY_PREFIX: &str = "e06.host_rollup_locator";
const MAX_ROLLUP_LOCATOR_TARGETS: usize = 64;
const MAX_ROLLUP_LOCATOR_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct HostRollupLocator {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
    pub targets: Vec<TimeBucket>,
}

pub(crate) fn host_locator_key(source_id: &str, event_id: &str) -> String {
    format!(
        "{HOST_LOCATOR_KEY_PREFIX}:{}:{source_id}:{event_id}",
        source_id.len()
    )
}

fn validate_locator_identity(source_id: &str, event_id: &str) -> Result<(), RollupError> {
    if source_id.is_empty()
        || source_id.len() > 128
        || source_id.bytes().any(|byte| byte.is_ascii_control())
        || event_id.is_empty()
        || event_id.len() > 512
        || event_id.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err("host rollup locator identity is invalid".into());
    }
    Ok(())
}

fn validate_host_locator(locator: &HostRollupLocator) -> Result<(), RollupError> {
    validate_locator_identity(&locator.source_id, &locator.event_id)?;
    if locator.targets.len() > MAX_ROLLUP_LOCATOR_TARGETS {
        return Err("host rollup locator exceeds its target bound".into());
    }
    for bucket in &locator.targets {
        bucket.validate().map_err(str::to_owned)?;
    }
    Ok(())
}

pub(crate) fn load_host_locator_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
) -> Result<Option<HostRollupLocator>, RollupError> {
    validate_locator_identity(source_id, event_id)?;
    let key = host_locator_key(source_id, event_id);
    let value: Option<String> = tx
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let Some(value) = value else {
        return Ok(None);
    };
    if value.len() > MAX_ROLLUP_LOCATOR_BYTES {
        return Err("host rollup locator exceeds its byte limit".into());
    }
    let locator: HostRollupLocator =
        serde_json::from_str(&value).map_err(|_| "host rollup locator is invalid".to_owned())?;
    validate_host_locator(&locator)?;
    if locator.source_id != source_id || locator.event_id != event_id {
        return Err("host rollup locator identity does not match its key".into());
    }
    Ok(Some(locator))
}

pub(crate) fn store_host_locator_in(
    tx: &Transaction<'_>,
    locator: &HostRollupLocator,
) -> Result<(), RollupError> {
    validate_host_locator(locator)?;
    let value = serde_json::to_string(locator)
        .map_err(|_| "host rollup locator serialization failed".to_owned())?;
    if value.len() > MAX_ROLLUP_LOCATOR_BYTES {
        return Err("host rollup locator exceeds its byte limit".into());
    }
    let key = host_locator_key(&locator.source_id, &locator.event_id);
    tx.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn validate_storage_arguments(
    source_id: &str,
    bucket: &TimeBucket,
    history_sequence: i64,
) -> Result<(), RollupError> {
    bucket.validate().map_err(str::to_owned)?;
    if source_id.is_empty()
        || source_id.len() > 128
        || !is_host_source(source_id)
        || history_sequence < 0
    {
        return Err("host rollup identity or watermark is invalid".into());
    }
    Ok(())
}

fn load_latest_host_state(
    connection: &Connection,
    source_id: &str,
    bucket: &TimeBucket,
    at_or_before: Option<i64>,
) -> Result<Option<(i64, HostRollup)>, RollupError> {
    let row: Option<(i64, i64, i64, i64, String)> = connection
        .query_row(
            "SELECT history_sequence, schema_version, coverage_complete,
                    details_expired, state_json
             FROM agenturm_e06_host_rollups
             WHERE source_id = ?1 AND timezone_id = ?2 AND local_label = ?3
               AND bucket_start_unix_ns = ?4 AND bucket_end_unix_ns = ?5
               AND (?6 IS NULL OR history_sequence <= ?6)
             ORDER BY history_sequence DESC LIMIT 1",
            params![
                source_id,
                bucket.timezone_id(),
                bucket.local_label(),
                bucket.start_unix_ns() as i64,
                bucket.end_unix_ns() as i64,
                at_or_before,
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|error| error.to_string())?;
    row.map(|(sequence, schema_version, complete, expired, json)| {
        if schema_version != HOST_ROLLUP_SCHEMA_VERSION || json.len() > MAX_ROLLUP_STATE_BYTES {
            return Err("stored host rollup has an unsupported schema or size".into());
        }
        let state: HostRollup =
            serde_json::from_str(&json).map_err(|_| "stored host rollup is invalid".to_owned())?;
        if complete != i64::from(state.coverage.complete)
            || usize::try_from(expired).ok() != Some(state.coverage.details_expired)
        {
            return Err("stored host rollup coverage header does not match state".into());
        }
        Ok((sequence, state))
    })
    .transpose()
}

fn store_host_state(
    connection: &Connection,
    state: &HostRollup,
    history_sequence: i64,
) -> Result<(), RollupError> {
    let state_json =
        serde_json::to_string(state).map_err(|_| "host rollup serialization failed".to_owned())?;
    if state_json.len() > MAX_ROLLUP_STATE_BYTES {
        return Err("host rollup exceeds its byte limit".into());
    }
    let public = state.query();
    connection
        .execute(
            "INSERT INTO agenturm_e06_host_rollups
                 (source_id, timezone_id, local_label,
                  bucket_start_unix_ns, bucket_end_unix_ns, history_sequence,
                  schema_version, coverage_complete, details_expired, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(source_id, timezone_id, local_label,
                         bucket_start_unix_ns, bucket_end_unix_ns, history_sequence)
             DO UPDATE SET schema_version = excluded.schema_version,
                           coverage_complete = excluded.coverage_complete,
                           details_expired = excluded.details_expired,
                           state_json = excluded.state_json",
            params![
                state.source_id,
                state.bucket.timezone_id(),
                state.bucket.local_label(),
                state.bucket.start_unix_ns() as i64,
                state.bucket.end_unix_ns() as i64,
                history_sequence,
                HOST_ROLLUP_SCHEMA_VERSION,
                i64::from(public.coverage.complete),
                public.coverage.details_expired as i64,
                state_json,
            ],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn validate_stored_host_state(
    state: &HostRollup,
    source_id: &str,
    bucket: &TimeBucket,
) -> Result<(), RollupError> {
    if state.source_id != source_id
        || state.bucket != *bucket
        || state.details.len() > MAX_HOST_ROLLUP_DETAILS
        || state.tombstones.len() > MAX_HOST_ROLLUP_IDENTITIES
        || state.expired_keys.len() > MAX_HOST_ROLLUP_IDENTITIES
        || state
            .folded
            .metrics
            .iter()
            .any(|(metric, values)| !values.unit.is_empty() && values.unit != metric.unit())
        || state.details.iter().any(|(key, row)| {
            *key != record_key(&row.source_id, &row.event_id)
                || row.source_id != source_id
                || !bucket.contains(row.observed_at_unix_ns)
                || validate_record(row).is_err()
        })
        || state.tombstones.iter().any(|(key, row)| {
            *key != record_key(&row.source_id, &row.event_id)
                || (row.source_id == source_id && bucket.contains(row.observed_at_unix_ns))
                || validate_record(row).is_err()
        })
    {
        return Err("stored host rollup does not match its bucket identity".into());
    }
    Ok(())
}
