//! Explicit local-time bucket identities shared by compact rollup reducers.
//!
//! The caller resolves the configured timezone and supplies its exact UTC
//! boundaries. This layer does not consult or guess timezone rules. Keeping the
//! stable zone identity and boundaries in the key makes 23-hour and 25-hour
//! local days (and the repeated hour at a DST fall-back) unambiguous.

#![allow(dead_code)]

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_ROLLUP_BUCKETS: usize = 4096;
pub const MAX_CALENDAR_TRANSITIONS: usize = 4096;
pub type RollupError = String;

/// Opaque, syntactically validated identity of the configured bucket timezone.
///
/// The storage helper deliberately does not validate membership in a timezone
/// database: the caller that resolves configuration owns that check. It does
/// require the caller to freeze a non-empty IANA-style identifier alongside
/// the UTC bucket bounds, and never derives those bounds from the local label.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct BucketZoneIdentity(String);

impl BucketZoneIdentity {
    pub fn new(timezone_id: impl Into<String>) -> Result<Self, &'static str> {
        let timezone_id = timezone_id.into();
        if !is_well_formed_zone_id(&timezone_id) {
            return Err("rollup timezone identity is invalid");
        }
        Ok(Self(timezone_id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn validate(&self) -> Result<(), &'static str> {
        if is_well_formed_zone_id(&self.0) {
            Ok(())
        } else {
            Err("rollup timezone identity is invalid")
        }
    }
}

fn is_well_formed_zone_id(timezone_id: &str) -> bool {
    !timezone_id.is_empty()
        && timezone_id.len() <= 128
        && timezone_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'+'))
        && timezone_id
            .split('/')
            .all(|component| !component.is_empty())
}

/// Validated half-open UTC bounds for a single frozen local-time bucket.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct UtcBucketBounds {
    start_unix_ns: u64,
    end_unix_ns: u64,
}

impl UtcBucketBounds {
    pub fn new(start_unix_ns: u64, end_unix_ns: u64) -> Result<Self, &'static str> {
        let bounds = Self {
            start_unix_ns,
            end_unix_ns,
        };
        bounds.validate()?;
        Ok(bounds)
    }

    pub const fn start_unix_ns(&self) -> u64 {
        self.start_unix_ns
    }

    pub const fn end_unix_ns(&self) -> u64 {
        self.end_unix_ns
    }

    fn validate(&self) -> Result<(), &'static str> {
        if self.start_unix_ns >= self.end_unix_ns || self.end_unix_ns > i64::MAX as u64 {
            return Err("rollup bucket bounds are invalid");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct TimeBucket {
    timezone_id: BucketZoneIdentity,
    /// Local date for a daily bucket, or local date/hour for an hourly bucket.
    /// The UTC bounds are also part of identity, so repeated wall-clock hours
    /// remain distinct.
    local_label: String,
    /// Flattening preserves the existing serialized shape for stored rollups.
    #[serde(flatten)]
    bounds: UtcBucketBounds,
}

impl TimeBucket {
    pub fn new(
        timezone_id: impl Into<String>,
        local_label: impl Into<String>,
        start_unix_ns: u64,
        end_unix_ns: u64,
    ) -> Result<Self, &'static str> {
        let bucket = Self {
            timezone_id: BucketZoneIdentity::new(timezone_id)?,
            local_label: local_label.into(),
            bounds: UtcBucketBounds::new(start_unix_ns, end_unix_ns)?,
        };
        bucket.validate()?;
        Ok(bucket)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        self.timezone_id.validate()?;
        if self.local_label.is_empty()
            || self.local_label.len() > 64
            || self.local_label.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err("rollup local bucket label is invalid");
        }
        self.bounds.validate()
    }

    pub fn start_unix_ns(&self) -> u64 {
        self.bounds.start_unix_ns()
    }

    pub fn end_unix_ns(&self) -> u64 {
        self.bounds.end_unix_ns()
    }

    pub fn timezone_id(&self) -> &str {
        self.timezone_id.as_str()
    }

    pub fn local_label(&self) -> &str {
        &self.local_label
    }

    pub fn contains(&self, timestamp_unix_ns: u64) -> bool {
        self.start_unix_ns() <= timestamp_unix_ns && timestamp_unix_ns < self.end_unix_ns()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimeBucketSeries {
    timezone_id: BucketZoneIdentity,
    buckets: Vec<TimeBucket>,
}

impl TimeBucketSeries {
    pub fn new(
        timezone_id: impl Into<String>,
        buckets: Vec<TimeBucket>,
    ) -> Result<Self, &'static str> {
        let timezone_id = BucketZoneIdentity::new(timezone_id)?;
        if buckets.len() > MAX_ROLLUP_BUCKETS {
            return Err("rollup bucket series exceeds its bound or has no timezone");
        }
        let mut prior_end = None;
        for bucket in &buckets {
            bucket.validate()?;
            if bucket.timezone_id != timezone_id
                || prior_end.is_some_and(|end| end > bucket.start_unix_ns())
            {
                return Err("rollup bucket series is mixed-zone or overlapping");
            }
            prior_end = Some(bucket.end_unix_ns());
        }
        Ok(Self {
            timezone_id,
            buckets,
        })
    }

    pub fn timezone_id(&self) -> &str {
        self.timezone_id.as_str()
    }

    pub fn buckets(&self) -> &[TimeBucket] {
        &self.buckets
    }

    /// Return the unique half-open bucket containing `timestamp`.
    pub fn bucket_for(&self, timestamp_unix_ns: u64) -> Option<&TimeBucket> {
        let index = self
            .buckets
            .partition_point(|bucket| bucket.end_unix_ns() <= timestamp_unix_ns);
        self.buckets
            .get(index)
            .filter(|bucket| bucket.contains(timestamp_unix_ns))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum CoverageReason {
    ScanLimit,
    UnverifiableCorrection,
    AmbiguousUsageOverlap,
    CostCurrencyLimit,
    /// Credit usage is intentionally not converted into token or reported-cost
    /// totals; the bucket is marked partial instead of summing unsupported units.
    CreditUsageExcluded,
    /// Reported cost referenced a span whose attribution target could not be
    /// resolved from the persisted trace history, so attribution is incomplete.
    UnresolvedAttribution,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollupCoverage {
    /// False means the visible aggregate may be incomplete. Detail expiry alone
    /// does not make this false when the already-folded aggregate is retained.
    pub complete: bool,
    pub records_seen: usize,
    pub details_expired: usize,
    pub details_retained: usize,
    pub partial_reasons: BTreeSet<CoverageReason>,
}

impl RollupCoverage {
    pub fn complete() -> Self {
        Self {
            complete: true,
            ..Self::default()
        }
    }

    pub fn mark_partial(&mut self, reason: CoverageReason) {
        self.complete = false;
        self.partial_reasons.insert(reason);
    }
}

/// One explicit offset transition supplied by the configured timezone owner.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CalendarTransition {
    pub at_unix_ns: u64,
    pub offset_seconds: i32,
}

/// Frozen local-calendar rules used to assign records to explicit UTC buckets.
///
/// The store never consults the host process timezone. Callers configure the
/// zone identity, its initial offset, and explicit transitions; a missing
/// transition therefore fails closed to the supplied rules rather than guessing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RollupCalendar {
    timezone_id: BucketZoneIdentity,
    initial_offset_seconds: i32,
    transitions: Vec<CalendarTransition>,
}

impl RollupCalendar {
    pub fn utc() -> Self {
        Self {
            timezone_id: BucketZoneIdentity::new("UTC").expect("UTC is a valid zone identity"),
            initial_offset_seconds: 0,
            transitions: Vec::new(),
        }
    }

    pub fn new(
        timezone_id: impl Into<String>,
        initial_offset_seconds: i32,
        transitions: Vec<CalendarTransition>,
    ) -> Result<Self, &'static str> {
        let timezone_id = BucketZoneIdentity::new(timezone_id)?;
        if !(-86_400..=86_400).contains(&initial_offset_seconds) {
            return Err("rollup calendar offset is invalid");
        }
        if transitions.len() > MAX_CALENDAR_TRANSITIONS {
            return Err("rollup calendar has too many transitions");
        }
        let mut previous = None;
        for transition in &transitions {
            if !(-86_400..=86_400).contains(&transition.offset_seconds)
                || previous.is_some_and(|at| at >= transition.at_unix_ns)
            {
                return Err("rollup calendar transitions are invalid or unordered");
            }
            previous = Some(transition.at_unix_ns);
        }
        Ok(Self {
            timezone_id,
            initial_offset_seconds,
            transitions,
        })
    }

    pub fn timezone_id(&self) -> &str {
        self.timezone_id.as_str()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let rebuilt = Self::new(
            self.timezone_id.as_str(),
            self.initial_offset_seconds,
            self.transitions.clone(),
        )?;
        if rebuilt != *self {
            return Err("rollup calendar validation changed its identity");
        }
        Ok(())
    }

    pub fn offset_at_unix_ns(&self, timestamp_unix_ns: u64) -> i32 {
        let index = self
            .transitions
            .partition_point(|transition| transition.at_unix_ns <= timestamp_unix_ns);
        index
            .checked_sub(1)
            .map_or(self.initial_offset_seconds, |prior| {
                self.transitions[prior].offset_seconds
            })
    }

    fn offset_at_seconds(&self, timestamp_seconds: i64) -> i32 {
        if timestamp_seconds < 0 {
            return self.initial_offset_seconds;
        }
        self.offset_at_unix_ns(timestamp_seconds as u64 * 1_000_000_000)
    }

    /// Return the daily bucket containing `timestamp_unix_ns`.
    pub fn daily_bucket(&self, timestamp_unix_ns: u64) -> Result<TimeBucket, &'static str> {
        let local_seconds =
            local_seconds(timestamp_unix_ns, self.offset_at_unix_ns(timestamp_unix_ns));
        let day = local_seconds.div_euclid(86_400);
        let start = self.local_day_boundary_ns(day)?;
        let end = self.local_day_boundary_ns(day + 1)?;
        TimeBucket::new(
            self.timezone_id.as_str(),
            format_civil_date(day),
            start,
            end,
        )
    }

    /// Return the hourly bucket containing `timestamp_unix_ns`. Bounds are
    /// clipped at explicit offset transitions so a repeated wall-clock hour
    /// produces two distinct buckets with the same local label.
    pub fn hourly_bucket(&self, timestamp_unix_ns: u64) -> Result<TimeBucket, &'static str> {
        let offset = self.offset_at_unix_ns(timestamp_unix_ns);
        let local_seconds = local_seconds(timestamp_unix_ns, offset);
        let hour_index = local_seconds.div_euclid(3_600);
        let nominal_start = hour_index * 3_600;
        let nominal_end = nominal_start + 3_600;
        let mut start = (nominal_start - i64::from(offset)) as u64 * 1_000_000_000;
        let mut end = (nominal_end - i64::from(offset)) as u64 * 1_000_000_000;
        for transition in &self.transitions {
            if transition.at_unix_ns <= timestamp_unix_ns && transition.at_unix_ns > start {
                start = transition.at_unix_ns;
            }
            if transition.at_unix_ns > timestamp_unix_ns && transition.at_unix_ns < end {
                end = transition.at_unix_ns;
            }
        }
        if timestamp_unix_ns < start || timestamp_unix_ns >= end {
            return Err("rollup calendar failed to bound timestamp");
        }
        let hour = local_seconds.div_euclid(3_600).rem_euclid(24);
        TimeBucket::new(
            self.timezone_id.as_str(),
            format!(
                "{}T{hour:02}",
                format_civil_date(day_of_local_seconds(local_seconds))
            ),
            start,
            end,
        )
    }

    /// Find the first UTC instant whose local date is at least `day`.
    fn local_day_boundary_ns(&self, day: i64) -> Result<u64, &'static str> {
        let nominal = day
            .checked_mul(86_400)
            .ok_or("rollup calendar date overflow")?;
        let mut low = nominal - 2 * 86_400;
        let mut high = nominal + 2 * 86_400;
        while low < high {
            let middle = low + (high - low) / 2;
            let local_day =
                day_of_local_seconds(middle + i64::from(self.offset_at_seconds(middle)));
            if local_day >= day {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        if low < 0 || day_of_local_seconds(low + i64::from(self.offset_at_seconds(low))) != day {
            return Err("rollup calendar boundary could not be resolved");
        }
        (low as u64)
            .checked_mul(1_000_000_000)
            .ok_or("rollup calendar boundary overflow")
    }
}

const ROLLUP_CALENDAR_KEY: &str = "e06.rollup_calendar";
const MAX_ROLLUP_CALENDAR_BYTES: usize = 512 * 1024;

/// Load the explicitly configured local calendar. Rollup admission requires
/// an explicit calendar; the store never guesses a process or UTC timezone.
pub(crate) fn load_rollup_calendar_in(
    connection: &Connection,
) -> Result<RollupCalendar, RollupError> {
    let value: Option<String> = connection
        .query_row(
            "SELECT value FROM agenturm_store_meta WHERE key = ?1",
            [ROLLUP_CALENDAR_KEY],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(|error| error.to_string())?;
    let Some(value) = value else {
        return Err("rollup calendar is not configured".into());
    };
    if value.len() > MAX_ROLLUP_CALENDAR_BYTES {
        return Err("rollup calendar exceeds its byte limit".into());
    }
    let calendar: RollupCalendar =
        serde_json::from_str(&value).map_err(|_| "rollup calendar is invalid".to_owned())?;
    calendar.validate().map_err(str::to_owned)?;
    Ok(calendar)
}

pub(crate) fn store_rollup_calendar_in(
    connection: &Connection,
    calendar: &RollupCalendar,
) -> Result<(), RollupError> {
    calendar.validate().map_err(str::to_owned)?;
    let value = serde_json::to_string(calendar)
        .map_err(|_| "rollup calendar serialization failed".to_owned())?;
    if value.len() > MAX_ROLLUP_CALENDAR_BYTES {
        return Err("rollup calendar exceeds its byte limit".into());
    }
    connection
        .execute(
            "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![ROLLUP_CALENDAR_KEY, value],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Convert a public retention snapshot watermark back to the raw history
/// sequence stored on rollup versions. Synthetic helper tests without a
/// retention table use an offset of zero.
pub(crate) fn raw_history_watermark(
    connection: &Connection,
    snapshot_watermark: u64,
) -> Result<i64, RollupError> {
    let has_retention: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'agenturm_retention_state')",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let offset: i64 = if has_retention {
        connection
            .query_row(
                "SELECT snapshot_offset FROM agenturm_retention_state WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?
    } else {
        0
    };
    let raw = i64::try_from(snapshot_watermark)
        .map_err(|_| "rollup snapshot watermark is invalid".to_owned())?
        .checked_sub(offset)
        .ok_or_else(|| "rollup snapshot watermark underflow".to_owned())?;
    if raw < 0 {
        return Err("rollup snapshot watermark precedes retention state".into());
    }
    Ok(raw)
}

fn local_seconds(timestamp_unix_ns: u64, offset_seconds: i32) -> i64 {
    (timestamp_unix_ns / 1_000_000_000) as i64 + i64::from(offset_seconds)
}

fn day_of_local_seconds(local_seconds: i64) -> i64 {
    local_seconds.div_euclid(86_400)
}

/// Convert a Unix-epoch civil day count to `YYYY-MM-DD`.
fn format_civil_date(days_since_epoch: i64) -> String {
    let (year, month, day) = civil_from_days(days_since_epoch);
    format!("{year:04}-{month:02}-{day:02}")
}

// Howard Hinnant's civil-from-days algorithm, using the Unix epoch (1970-01-01).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}
