//! Explicit local-time bucket identities shared by compact rollup reducers.
//!
//! The caller resolves the timezone rules and supplies UTC boundaries. Keeping
//! those boundaries in the key makes 23-hour and 25-hour local days (and the
//! repeated hour at a DST fall-back) unambiguous without guessing timezone
//! rules in storage.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_ROLLUP_BUCKETS: usize = 4096;
pub type RollupError = String;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct TimeBucket {
    pub timezone_id: String,
    /// Local date for a daily bucket, or local date/hour for an hourly bucket.
    /// The UTC bounds are also part of identity, so repeated wall-clock hours
    /// remain distinct.
    pub local_label: String,
    pub start_unix_ns: u64,
    pub end_unix_ns: u64,
}

impl TimeBucket {
    pub fn new(
        timezone_id: impl Into<String>,
        local_label: impl Into<String>,
        start_unix_ns: u64,
        end_unix_ns: u64,
    ) -> Result<Self, &'static str> {
        let bucket = Self {
            timezone_id: timezone_id.into(),
            local_label: local_label.into(),
            start_unix_ns,
            end_unix_ns,
        };
        bucket.validate()?;
        Ok(bucket)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.timezone_id.is_empty()
            || self.timezone_id.len() > 128
            || !self.timezone_id.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'+')
            })
        {
            return Err("rollup timezone identity is invalid");
        }
        if self.local_label.is_empty()
            || self.local_label.len() > 64
            || self.local_label.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err("rollup local bucket label is invalid");
        }
        if self.start_unix_ns >= self.end_unix_ns || self.end_unix_ns > i64::MAX as u64 {
            return Err("rollup bucket bounds are invalid");
        }
        Ok(())
    }

    pub fn contains(&self, timestamp_unix_ns: u64) -> bool {
        self.start_unix_ns <= timestamp_unix_ns && timestamp_unix_ns < self.end_unix_ns
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TimeBucketSeries {
    timezone_id: String,
    buckets: Vec<TimeBucket>,
}

impl TimeBucketSeries {
    pub fn new(
        timezone_id: impl Into<String>,
        buckets: Vec<TimeBucket>,
    ) -> Result<Self, &'static str> {
        let timezone_id = timezone_id.into();
        if timezone_id.is_empty() || buckets.len() > MAX_ROLLUP_BUCKETS {
            return Err("rollup bucket series exceeds its bound or has no timezone");
        }
        let mut prior_end = None;
        for bucket in &buckets {
            bucket.validate()?;
            if bucket.timezone_id != timezone_id
                || prior_end.is_some_and(|end| end > bucket.start_unix_ns)
            {
                return Err("rollup bucket series is mixed-zone or overlapping");
            }
            prior_end = Some(bucket.end_unix_ns);
        }
        Ok(Self {
            timezone_id,
            buckets,
        })
    }

    pub fn timezone_id(&self) -> &str {
        &self.timezone_id
    }

    pub fn buckets(&self) -> &[TimeBucket] {
        &self.buckets
    }

    /// Return the unique half-open bucket containing `timestamp`.
    pub fn bucket_for(&self, timestamp_unix_ns: u64) -> Option<&TimeBucket> {
        let index = self
            .buckets
            .partition_point(|bucket| bucket.end_unix_ns <= timestamp_unix_ns);
        self.buckets
            .get(index)
            .filter(|bucket| bucket.contains(timestamp_unix_ns))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum CoverageReason {
    ScanLimit,
    UnverifiableCorrection,
    CostCurrencyLimit,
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
