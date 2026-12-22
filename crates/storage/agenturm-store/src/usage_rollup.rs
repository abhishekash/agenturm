//! Bounded, provider-neutral daily usage rollups.
//!
//! This reducer consumes already-admitted usage evidence. Linking a span to a
//! native source/session is deliberately an input fact supplied by the
//! admission/query layer; this module does not infer a provider or widen a
//! caller's authorization. Reported costs are copied as reported and never
//! priced or converted.

#![allow(dead_code)]

use super::rollup_bucket::{
    CoverageReason, RollupCoverage, RollupError, TimeBucket, TimeBucketSeries,
    raw_history_watermark,
};
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use rusqlite::Transaction;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_USAGE_ROLLUP_DETAILS: usize = 16_384;
const MAX_USAGE_ROLLUP_IDENTITIES: usize = 16_384;
const MAX_USAGE_ROLLUP_SESSIONS: usize = 16_384;
const MAX_COST_CURRENCIES: usize = 16;
const MAX_ROLLUP_STATE_BYTES: usize = 16 * 1024 * 1024;
const USAGE_ROLLUP_SCHEMA_VERSION: i64 = 1;

/// Isolated E06 fragment. The orchestrator composes this with other v3
/// fragments; this module never changes the shared compact schema inventory.
pub const SCHEMA_FRAGMENT: &str = r#"
CREATE TABLE agenturm_e06_usage_rollups (
    source_id TEXT NOT NULL CHECK(length(source_id) BETWEEN 1 AND 128),
    session_id TEXT NOT NULL,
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
        source_id, session_id, timezone_id, local_label,
        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
    )
) WITHOUT ROWID;

CREATE INDEX agenturm_e06_usage_rollups_by_watermark
    ON agenturm_e06_usage_rollups (
        source_id, session_id, timezone_id, local_label,
        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence DESC
    );
"#;
pub const USAGE_ROLLUP_SCHEMA_FRAGMENT: &str = SCHEMA_FRAGMENT;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct UsageScope {
    pub source_id: String,
    /// `None` means source scope; `Some` is an exact session scope.
    pub session_id: Option<String>,
}

impl UsageScope {
    pub fn new(
        source_id: impl Into<String>,
        session_id: Option<String>,
    ) -> Result<Self, &'static str> {
        let scope = Self {
            source_id: source_id.into(),
            session_id,
        };
        if scope.source_id.is_empty()
            || scope.source_id.len() > 128
            || scope.source_id.bytes().any(|byte| byte.is_ascii_control())
            || scope
                .session_id
                .as_deref()
                .is_some_and(|session| session.is_empty() || session.len() > 256)
        {
            return Err("usage rollup scope is invalid");
        }
        ExtensionId::parse(scope.source_id.clone())
            .map_err(|_| "usage rollup source is invalid")?;
        Ok(scope)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageAttribution {
    pub target_source_id: String,
    pub target_session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageValues {
    /// Input, output, cache-read, cache-write, reasoning-output, total.
    pub values: [Option<u64>; 6],
}

impl UsageValues {
    pub const fn new(values: [Option<u64>; 6]) -> Self {
        Self { values }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum UsageEvidence {
    Native(UsageValues),
    Span {
        values: UsageValues,
        attribution: Option<UsageAttribution>,
    },
    ReportedCost {
        currency: String,
        nanounits: u64,
        attribution: Option<UsageAttribution>,
    },
    CreditUsage {
        nanocredits: u64,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageRecord {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub session_id: Option<String>,
    #[serde(default)]
    pub unresolved_attribution: bool,
    pub evidence: UsageEvidence,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageCounters {
    pub reports: usize,
    /// The sum is `None` until at least one report supplies that counter.
    pub sums: [Option<u128>; 6],
    pub known_reports: [usize; 6],
}

impl UsageCounters {
    fn add(&mut self, values: UsageValues) {
        self.reports = self.reports.saturating_add(1);
        for (index, value) in values.values.into_iter().enumerate() {
            if let Some(value) = value {
                self.known_reports[index] = self.known_reports[index].saturating_add(1);
                self.sums[index] = Some(self.sums[index].unwrap_or_default() + u128::from(value));
            }
        }
    }

    fn absorb(&mut self, other: &Self) {
        self.reports = self.reports.saturating_add(other.reports);
        for index in 0..self.sums.len() {
            self.known_reports[index] =
                self.known_reports[index].saturating_add(other.known_reports[index]);
            if let Some(value) = other.sums[index] {
                self.sums[index] = Some(self.sums[index].unwrap_or_default() + value);
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UsageCostTotal {
    pub currency: String,
    /// Decimal text preserves the exact sum without SQLite INTEGER overflow.
    pub nanounits: String,
    pub reports: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct CostTotals {
    values: BTreeMap<String, (u128, usize)>,
}

impl CostTotals {
    fn add(&mut self, currency: &str, nanounits: u64, coverage: &mut RollupCoverage) {
        let is_valid = currency.len() == 3
            && currency.bytes().all(|byte| byte.is_ascii_uppercase())
            && nanounits <= i64::MAX as u64;
        if !is_valid {
            coverage.mark_partial(CoverageReason::ScanLimit);
            return;
        }
        if let Some((total, reports)) = self.values.get_mut(currency) {
            *total += u128::from(nanounits);
            *reports = reports.saturating_add(1);
            return;
        }
        if self.values.len() < MAX_COST_CURRENCIES {
            self.values
                .insert(currency.to_owned(), (u128::from(nanounits), 1));
            return;
        }
        coverage.mark_partial(CoverageReason::CostCurrencyLimit);
        // Keep the lexically smallest bounded currency set regardless of the
        // order in which evidence arrived. The bucket remains explicitly
        // partial because at least one producer-reported currency was omitted.
        if self
            .values
            .last_key_value()
            .is_some_and(|(last, _)| currency < last.as_str())
        {
            self.values.pop_last();
            self.values
                .insert(currency.to_owned(), (u128::from(nanounits), 1));
        }
    }

    fn absorb(&mut self, other: &Self, coverage: &mut RollupCoverage) {
        for (currency, (amount, reports)) in &other.values {
            if let Some((total, current_reports)) = self.values.get_mut(currency) {
                *total += amount;
                *current_reports = current_reports.saturating_add(*reports);
            } else if self.values.len() < MAX_COST_CURRENCIES {
                self.values.insert(currency.clone(), (*amount, *reports));
            } else {
                coverage.mark_partial(CoverageReason::CostCurrencyLimit);
                if self
                    .values
                    .last_key_value()
                    .is_some_and(|(last, _)| currency < last)
                {
                    self.values.pop_last();
                    self.values.insert(currency.clone(), (*amount, *reports));
                }
            }
        }
    }

    fn public(&self) -> Vec<UsageCostTotal> {
        self.values
            .iter()
            .map(|(currency, (nanounits, reports))| UsageCostTotal {
                currency: currency.clone(),
                nanounits: nanounits.to_string(),
                reports: *reports,
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
struct UsageAccumulator {
    native: UsageCounters,
    span: UsageCounters,
    native_by_session: BTreeMap<Option<String>, UsageCounters>,
    linked_span_sessions: BTreeSet<Option<String>>,
    costs: CostTotals,
    coverage: RollupCoverage,
}

impl UsageAccumulator {
    fn add(&mut self, record: &UsageRecord, scope: &UsageScope) {
        self.coverage.records_seen = self.coverage.records_seen.saturating_add(1);
        if record.unresolved_attribution {
            self.coverage
                .mark_partial(CoverageReason::UnresolvedAttribution);
        }
        match &record.evidence {
            UsageEvidence::Native(values) => {
                self.native.add(*values);
                let key = record.session_id.clone();
                if !self.native_by_session.contains_key(&key)
                    && self.native_by_session.len() == MAX_USAGE_ROLLUP_SESSIONS
                {
                    self.coverage.mark_partial(CoverageReason::ScanLimit);
                } else {
                    self.native_by_session.entry(key).or_default().add(*values);
                }
            }
            UsageEvidence::Span {
                values,
                attribution,
            } => {
                self.span.add(*values);
                if let Some(attribution) = attribution
                    && attribution.target_source_id == scope.source_id
                    && attribution.target_session_id.is_some()
                {
                    self.linked_span_sessions
                        .insert(attribution.target_session_id.clone());
                }
            }
            UsageEvidence::ReportedCost {
                currency,
                nanounits,
                ..
            } => self.costs.add(currency, *nanounits, &mut self.coverage),
            UsageEvidence::CreditUsage { .. } => {
                self.coverage
                    .mark_partial(CoverageReason::CreditUsageExcluded);
            }
        }
    }

    fn absorb(&mut self, other: &Self) {
        self.native.absorb(&other.native);
        self.span.absorb(&other.span);
        for (session, counters) in &other.native_by_session {
            if !self.native_by_session.contains_key(session)
                && self.native_by_session.len() == MAX_USAGE_ROLLUP_SESSIONS
            {
                self.coverage.mark_partial(CoverageReason::ScanLimit);
            } else {
                self.native_by_session
                    .entry(session.clone())
                    .or_default()
                    .absorb(counters);
            }
        }
        self.linked_span_sessions
            .extend(other.linked_span_sessions.iter().cloned());
        self.costs.absorb(&other.costs, &mut self.coverage);
        self.coverage.records_seen = self
            .coverage
            .records_seen
            .saturating_add(other.coverage.records_seen);
        self.coverage
            .partial_reasons
            .extend(other.coverage.partial_reasons.iter().copied());
        self.coverage.complete &= other.coverage.complete;
        self.coverage.details_expired = self
            .coverage
            .details_expired
            .saturating_add(other.coverage.details_expired);
    }

    fn result(&self, window: &TimeBucket, coverage: RollupCoverage) -> UsageBucketRollup {
        // Always combine the complete native counter first. Per-session native
        // counters are only for overlap reporting and may be bounded separately.
        let mut combined = self.span.clone();
        combined.absorb(&self.native);
        let mut possibly_overlapping_native_reports = 0usize;
        for (session, counters) in &self.native_by_session {
            if self.linked_span_sessions.contains(session) {
                // Attribution establishes a possible overlap, not exact
                // provenance identity. Keep both contributions and report the
                // ambiguity rather than dropping native evidence by session.
                possibly_overlapping_native_reports =
                    possibly_overlapping_native_reports.saturating_add(counters.reports);
            }
        }
        let mut coverage = coverage;
        if possibly_overlapping_native_reports > 0 {
            coverage.mark_partial(CoverageReason::AmbiguousUsageOverlap);
        }
        UsageBucketRollup {
            bucket: window.clone(),
            native: self.native.clone(),
            span: self.span.clone(),
            combined,
            costs: self.costs.public(),
            possibly_overlapping_native_reports,
            coverage,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageBucketRollup {
    pub bucket: TimeBucket,
    pub native: UsageCounters,
    pub span: UsageCounters,
    pub combined: UsageCounters,
    pub costs: Vec<UsageCostTotal>,
    /// Native reports sharing only an attributed session with span usage.
    /// They remain in `combined`; this count is not a deduplicated/excluded set.
    pub possibly_overlapping_native_reports: usize,
    pub coverage: RollupCoverage,
}

#[derive(Clone, Debug)]
pub struct UsageRollupUpdate {
    pub scope: UsageScope,
    pub bucket: TimeBucket,
    pub history_sequence: i64,
    pub record: UsageRecord,
}

#[derive(Clone, Debug)]
pub struct UsageRollupQuery {
    pub scope: UsageScope,
    pub timezone_id: String,
    pub buckets: Vec<TimeBucket>,
}

impl UsageRollupQuery {
    pub fn new(
        scope: UsageScope,
        timezone_id: impl Into<String>,
        buckets: Vec<TimeBucket>,
    ) -> Result<Self, &'static str> {
        let timezone_id = timezone_id.into();
        TimeBucketSeries::new(timezone_id.clone(), buckets.clone())?;
        Ok(Self {
            scope,
            timezone_id,
            buckets,
        })
    }

    fn validate(&self) -> Result<(), &'static str> {
        UsageScope::new(self.scope.source_id.clone(), self.scope.session_id.clone())?;
        TimeBucketSeries::new(self.timezone_id.clone(), self.buckets.clone())?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageBucketAvailability {
    Available,
    Partial,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageBucketRead {
    pub bucket: TimeBucket,
    pub availability: UsageBucketAvailability,
    pub totals: Option<UsageBucketRollup>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageRollupPage {
    pub snapshot: ReadSnapshot,
    pub buckets: Vec<UsageBucketRead>,
}

/// One source/session/day rollup. Retained details are bounded; expired detail
/// is folded into compact counters before being forgotten. A correction to
/// folded-away detail cannot be guessed and instead marks the affected bucket
/// unverifiable while preserving the previous aggregate as evidence.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UsageRollup {
    bucket: TimeBucket,
    scope: UsageScope,
    details: BTreeMap<String, UsageRecord>,
    #[serde(default)]
    tombstones: BTreeMap<String, UsageRecord>,
    // Missing in older serialized state: fail closed rather than allowing a
    // replay whose removal revision was not retained to re-enter the bucket.
    #[serde(default)]
    tombstone_index_complete: bool,
    expired_keys: BTreeMap<String, u32>,
    expired_index_complete: bool,
    folded: UsageAccumulator,
    coverage: RollupCoverage,
}

impl UsageRollup {
    pub fn new(bucket: TimeBucket, scope: UsageScope) -> Result<Self, &'static str> {
        bucket.validate()?;
        Ok(Self {
            bucket,
            scope,
            details: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            tombstone_index_complete: true,
            expired_keys: BTreeMap::new(),
            expired_index_complete: true,
            folded: UsageAccumulator {
                coverage: RollupCoverage::complete(),
                ..UsageAccumulator::default()
            },
            coverage: RollupCoverage::complete(),
        })
    }

    pub fn apply(&mut self, record: UsageRecord) -> Result<bool, &'static str> {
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
                return Err("usage event revision conflicts with retained contribution");
            }
            if record_in_scope(&record, &self.scope)
                && self.bucket.contains(record.observed_at_unix_ns)
            {
                self.tombstones.remove(&key);
                self.details.insert(key, record);
            } else {
                self.details.remove(&key);
                self.remember_tombstone(key, record);
            }
            self.rebuild_detail_coverage();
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
                return Err("usage event revision conflicts with removed contribution");
            }
            if record_in_scope(&record, &self.scope)
                && self.bucket.contains(record.observed_at_unix_ns)
            {
                if self.details.len() >= MAX_USAGE_ROLLUP_DETAILS {
                    return Err("usage rollup detail limit exceeded");
                }
                self.tombstones.remove(&key);
                self.details.insert(key, record);
            } else {
                self.tombstones.insert(key, record);
            }
            self.rebuild_detail_coverage();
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
        if !record_in_scope(&record, &self.scope)
            || !self.bucket.contains(record.observed_at_unix_ns)
        {
            return Ok(false);
        }
        if self.details.len() >= MAX_USAGE_ROLLUP_DETAILS {
            return Err("usage rollup detail limit exceeded");
        }
        self.details.insert(key, record);
        self.rebuild_detail_coverage();
        Ok(true)
    }

    /// Apply a correction whose earlier revision already folded in one of the
    /// event's previous target buckets. Such a correction cannot contribute to
    /// any target without risking a second contribution alongside folded
    /// evidence, so it only checks indexed revision state and marks coverage
    /// unverifiable. In particular, a tombstone is preserved and never
    /// resurrected into a detail row.
    pub fn apply_expired_correction(&mut self, record: UsageRecord) -> Result<bool, &'static str> {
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
                return Err("usage event revision conflicts with retained contribution");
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
                return Err("usage event revision conflicts with removed contribution");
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

    /// Fold details strictly before the cutoff. The operation is idempotent:
    /// folded rows leave the detail map and are never added to the aggregate a
    /// second time.
    pub fn expire_details_before(&mut self, cutoff_unix_ns: u64) {
        let expired: Vec<_> = self
            .details
            .iter()
            .filter(|(_, row)| row.observed_at_unix_ns < cutoff_unix_ns)
            .map(|(key, row)| (key.clone(), row.clone()))
            .collect();
        for (key, row) in expired {
            self.folded.add(&row, &self.scope);
            self.coverage.details_expired = self.coverage.details_expired.saturating_add(1);
            if self.expired_keys.len() < MAX_USAGE_ROLLUP_IDENTITIES {
                self.expired_keys.insert(key.clone(), row.revision);
            } else {
                self.expired_index_complete = false;
            }
            self.details.remove(&key);
        }
        self.rebuild_detail_coverage();
    }

    pub fn query(&self) -> UsageBucketRollup {
        let mut combined = self.folded.clone();
        let detail = accumulate_records(self.details.values(), &self.scope);
        combined.absorb(&detail);
        let mut coverage = self.coverage.clone();
        clear_derived_reasons(&mut coverage);
        coverage.details_retained = self.details.len();
        coverage.details_expired = coverage
            .details_expired
            .max(combined.coverage.details_expired);
        coverage.complete &= combined.coverage.complete;
        coverage
            .partial_reasons
            .extend(combined.coverage.partial_reasons.iter().copied());
        combined.result(&self.bucket, coverage)
    }

    pub fn scope(&self) -> &UsageScope {
        &self.scope
    }

    pub fn mark_partial(&mut self, reason: CoverageReason) {
        self.coverage.mark_partial(reason);
    }

    fn rebuild_detail_coverage(&mut self) {
        self.coverage.details_retained = self.details.len();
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

    fn remember_tombstone(&mut self, key: String, record: UsageRecord) {
        if self.tombstones.contains_key(&key) || self.tombstones.len() < MAX_USAGE_ROLLUP_IDENTITIES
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

fn clear_derived_reasons(coverage: &mut RollupCoverage) {
    let removed_ambig = coverage
        .partial_reasons
        .remove(&CoverageReason::AmbiguousUsageOverlap);
    let removed_credit = coverage
        .partial_reasons
        .remove(&CoverageReason::CreditUsageExcluded);
    let removed_unresolved = coverage
        .partial_reasons
        .remove(&CoverageReason::UnresolvedAttribution);
    if (removed_ambig || removed_credit || removed_unresolved)
        && coverage.partial_reasons.is_empty()
    {
        coverage.complete = true;
    }
}

fn record_key(source_id: &str, event_id: &str) -> String {
    // Both components reject control bytes, so NUL is an unambiguous in-memory
    // separator and serializes safely as part of the JSON map key.
    format!("{source_id}\0{event_id}")
}

fn validate_record(record: &UsageRecord) -> Result<(), &'static str> {
    if record.source_id.is_empty()
        || record.source_id.len() > 128
        || record.source_id.bytes().any(|byte| byte.is_ascii_control())
        || record.event_id.is_empty()
        || record.event_id.len() > 512
        || record.event_id.bytes().any(|byte| byte.is_ascii_control())
        || record.observed_at_unix_ns == 0
        || record.observed_at_unix_ns > i64::MAX as u64
        || record
            .session_id
            .as_deref()
            .is_some_and(|session| session.is_empty() || session.len() > 256)
    {
        return Err("usage rollup record is invalid");
    }
    ExtensionId::parse(record.source_id.clone()).map_err(|_| "usage rollup source is invalid")?;
    let attribution_is_invalid = match &record.evidence {
        UsageEvidence::Span { attribution, .. }
        | UsageEvidence::ReportedCost { attribution, .. } => {
            attribution.as_ref().is_some_and(|target| {
                ExtensionId::parse(target.target_source_id.clone()).is_err()
                    || target
                        .target_session_id
                        .as_deref()
                        .is_some_and(|session| session.is_empty() || session.len() > 256)
            })
        }
        UsageEvidence::Native(_) | UsageEvidence::CreditUsage { .. } => false,
    };
    if attribution_is_invalid {
        return Err("usage rollup attribution is invalid");
    }
    if let UsageEvidence::ReportedCost {
        currency,
        nanounits,
        attribution,
    } = &record.evidence
        && (currency.len() != 3
            || !currency.bytes().all(|byte| byte.is_ascii_uppercase())
            || *nanounits > i64::MAX as u64
            || attribution.as_ref().is_some_and(|target| {
                target.target_source_id.is_empty() || target.target_session_id.is_none()
            }))
    {
        return Err("reported usage cost is invalid");
    }
    Ok(())
}

fn record_in_scope(record: &UsageRecord, scope: &UsageScope) -> bool {
    let direct = record.source_id == scope.source_id
        && scope
            .session_id
            .as_deref()
            .is_none_or(|session| record.session_id.as_deref() == Some(session));
    if direct {
        return true;
    }
    let target = match &record.evidence {
        UsageEvidence::Span { attribution, .. }
        | UsageEvidence::ReportedCost { attribution, .. } => attribution.as_ref(),
        UsageEvidence::Native(_) | UsageEvidence::CreditUsage { .. } => None,
    };
    target.is_some_and(|target| {
        target.target_source_id == scope.source_id
            && scope
                .session_id
                .as_deref()
                .is_none_or(|session| target.target_session_id.as_deref() == Some(session))
    })
}

fn accumulate_records<'a>(
    records: impl IntoIterator<Item = &'a UsageRecord>,
    scope: &UsageScope,
) -> UsageAccumulator {
    let mut output = UsageAccumulator {
        coverage: RollupCoverage::complete(),
        ..UsageAccumulator::default()
    };
    let mut seen = 0usize;
    for record in records {
        seen = seen.saturating_add(1);
        if seen > MAX_USAGE_ROLLUP_DETAILS {
            output.coverage.mark_partial(CoverageReason::ScanLimit);
            break;
        }
        if record_in_scope(record, scope) {
            output.add(record, scope);
        }
    }
    output
}

/// Install this module's fragment only on the synthetic test connection. The
/// orchestrator composes it with the other v3 fragments and validates inventory.
pub fn install_usage_rollup_schema(connection: &Connection) -> Result<(), RollupError> {
    connection
        .execute_batch(USAGE_ROLLUP_SCHEMA_FRAGMENT)
        .map_err(|error| error.to_string())
}

/// Caller-owned transaction mutation. The exact event/revision state and
/// history watermark are versioned together for pinned reads.
pub(crate) fn apply_usage_rollup_in(
    tx: &Transaction<'_>,
    update: &UsageRollupUpdate,
) -> Result<(), RollupError> {
    validate_storage_arguments(&update.scope, &update.bucket, update.history_sequence)?;
    let current = load_latest_usage_state(tx, &update.scope, &update.bucket, None)?;
    let mut rollup = match current {
        Some((latest_sequence, state)) => {
            if update.history_sequence < latest_sequence {
                return Err("usage rollup watermark regressed".into());
            }
            state
        }
        None => {
            UsageRollup::new(update.bucket.clone(), update.scope.clone()).map_err(str::to_owned)?
        }
    };
    let before_state =
        serde_json::to_string(&rollup).map_err(|_| "usage rollup serialization failed")?;
    let contribution_changed = rollup.apply(update.record.clone()).map_err(str::to_owned)?;
    let after_state =
        serde_json::to_string(&rollup).map_err(|_| "usage rollup serialization failed")?;
    if contribution_changed || before_state != after_state {
        store_usage_state(tx, &rollup, update.history_sequence)?;
    }
    Ok(())
}

/// No-contribution correction path for targets whose earlier revision has
/// already folded in at least one previous target bucket.
pub(crate) fn apply_expired_usage_rollup_correction_in(
    tx: &Transaction<'_>,
    update: &UsageRollupUpdate,
) -> Result<(), RollupError> {
    validate_storage_arguments(&update.scope, &update.bucket, update.history_sequence)?;
    let current = load_latest_usage_state(tx, &update.scope, &update.bucket, None)?;
    let mut rollup = match current {
        Some((latest_sequence, state)) => {
            if update.history_sequence < latest_sequence {
                return Err("usage rollup watermark regressed".into());
            }
            state
        }
        None => {
            UsageRollup::new(update.bucket.clone(), update.scope.clone()).map_err(str::to_owned)?
        }
    };
    let before_state =
        serde_json::to_string(&rollup).map_err(|_| "usage rollup serialization failed")?;
    let contribution_changed = rollup
        .apply_expired_correction(update.record.clone())
        .map_err(str::to_owned)?;
    let after_state =
        serde_json::to_string(&rollup).map_err(|_| "usage rollup serialization failed")?;
    if contribution_changed || before_state != after_state {
        store_usage_state(tx, &rollup, update.history_sequence)?;
    }
    Ok(())
}

/// Whether this target bucket may already have folded an earlier revision of
/// the event. Admission uses this before extending a moved correction into a
/// new bucket so folded totals are not counted a second time.
pub(crate) fn usage_rollup_target_expired_in(
    tx: &Transaction<'_>,
    scope: &UsageScope,
    bucket: &TimeBucket,
    source_id: &str,
    event_id: &str,
) -> Result<bool, RollupError> {
    let Some((_, state)) = load_latest_usage_state(tx, scope, bucket, None)? else {
        return Ok(false);
    };
    Ok(state.has_expired_contribution(source_id, event_id))
}

/// Read only the requested source/scope and bucket set at a pinned snapshot.
/// Missing historical versions are reported as unavailable; current state is
/// never substituted for an older watermark.
pub(crate) fn query_usage_rollups_in(
    tx: &Transaction<'_>,
    query: &UsageRollupQuery,
    snapshot: ReadSnapshot,
) -> Result<UsageRollupPage, RollupError> {
    query.validate().map_err(str::to_owned)?;
    let watermark = raw_history_watermark(tx, snapshot.watermark())?;
    let mut buckets = Vec::with_capacity(query.buckets.len());
    for bucket in &query.buckets {
        let Some((_, state)) = load_latest_usage_state(tx, &query.scope, bucket, Some(watermark))?
        else {
            buckets.push(UsageBucketRead {
                bucket: bucket.clone(),
                availability: UsageBucketAvailability::Unavailable,
                totals: None,
            });
            continue;
        };
        validate_stored_usage_state(&state, &query.scope, bucket)?;
        let totals = state.query();
        let availability = if totals.coverage.complete {
            UsageBucketAvailability::Available
        } else {
            UsageBucketAvailability::Partial
        };
        buckets.push(UsageBucketRead {
            bucket: bucket.clone(),
            availability,
            totals: Some(totals),
        });
    }
    Ok(UsageRollupPage { snapshot, buckets })
}

/// Fold detail rows before retention deletion. The caller supplies and owns
/// the surrounding transaction and sequence allocation.
pub fn expire_usage_rollup_details_in(
    tx: &Transaction<'_>,
    scope: &UsageScope,
    bucket: &TimeBucket,
    history_sequence: i64,
    cutoff_unix_ns: u64,
) -> Result<usize, RollupError> {
    validate_storage_arguments(scope, bucket, history_sequence)?;
    if cutoff_unix_ns > i64::MAX as u64 {
        return Err("usage rollup expiry cutoff is invalid".into());
    }
    let Some((latest_sequence, mut state)) = load_latest_usage_state(tx, scope, bucket, None)?
    else {
        return Ok(0);
    };
    if history_sequence < latest_sequence {
        return Err("usage rollup watermark regressed".into());
    }
    let before = state.coverage.details_expired;
    state.expire_details_before(cutoff_unix_ns);
    let expired = state.coverage.details_expired.saturating_sub(before);
    if expired > 0 {
        store_usage_state(tx, &state, history_sequence)?;
    }
    Ok(expired)
}

pub fn mark_usage_rollup_partial_in(
    tx: &Transaction<'_>,
    scope: &UsageScope,
    bucket: &TimeBucket,
    history_sequence: i64,
    reason: CoverageReason,
) -> Result<bool, RollupError> {
    validate_storage_arguments(scope, bucket, history_sequence)?;
    let Some((latest_sequence, mut state)) = load_latest_usage_state(tx, scope, bucket, None)?
    else {
        return Ok(false);
    };
    if history_sequence < latest_sequence {
        return Err("usage rollup watermark regressed".into());
    }
    let was_complete = state.coverage.complete;
    let already_marked = state.coverage.partial_reasons.contains(&reason);
    state.mark_partial(reason);
    if was_complete || !already_marked {
        store_usage_state(tx, &state, history_sequence)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Cursor over the persisted usage bucket key in primary-key order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct UsageBucketCursor {
    pub source_id: String,
    pub session_id: String,
    pub timezone_id: String,
    pub local_label: String,
    pub bucket_start_unix_ns: i64,
    pub bucket_end_unix_ns: i64,
}

impl UsageBucketCursor {
    pub(crate) fn from_bucket(
        scope: &UsageScope,
        bucket: &TimeBucket,
    ) -> Result<Self, RollupError> {
        let start = i64::try_from(bucket.start_unix_ns())
            .map_err(|_| "usage rollup bucket start exceeds SQLite INTEGER".to_owned())?;
        let end = i64::try_from(bucket.end_unix_ns())
            .map_err(|_| "usage rollup bucket end exceeds SQLite INTEGER".to_owned())?;
        Ok(Self {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone().unwrap_or_default(),
            timezone_id: bucket.timezone_id().to_owned(),
            local_label: bucket.local_label().to_owned(),
            bucket_start_unix_ns: start,
            bucket_end_unix_ns: end,
        })
    }
}

/// List one bounded page of persisted usage buckets (latest row per bucket
/// key) in primary-key order starting strictly after `cursor`.
pub(crate) fn list_usage_rollup_buckets_batch_in(
    tx: &Transaction<'_>,
    cursor: Option<&UsageBucketCursor>,
    limit: usize,
) -> Result<Vec<(UsageScope, TimeBucket)>, RollupError> {
    if limit == 0 {
        return Err("usage rollup bucket page limit must be positive".into());
    }
    let limit = i64::try_from(limit).map_err(|_| "usage rollup bucket page limit is invalid")?;
    let cursor_source = cursor.map(|value| value.source_id.as_str());
    let cursor_session = cursor.map(|value| value.session_id.as_str());
    let cursor_timezone = cursor.map(|value| value.timezone_id.as_str());
    let cursor_label = cursor.map(|value| value.local_label.as_str());
    let cursor_start = cursor.map(|value| value.bucket_start_unix_ns);
    let cursor_end = cursor.map(|value| value.bucket_end_unix_ns);
    let mut statement = tx
        .prepare(
            "SELECT source_id, session_id, timezone_id, local_label,
                    bucket_start_unix_ns, bucket_end_unix_ns
             FROM agenturm_e06_usage_rollups
             WHERE (?1 IS NULL OR
                    (source_id, session_id, timezone_id, local_label,
                     bucket_start_unix_ns, bucket_end_unix_ns)
                    > (?2, ?3, ?4, ?5, ?6, ?7))
             GROUP BY source_id, session_id, timezone_id, local_label,
                      bucket_start_unix_ns, bucket_end_unix_ns
             ORDER BY source_id, session_id, timezone_id, local_label,
                      bucket_start_unix_ns, bucket_end_unix_ns
             LIMIT ?8",
        )
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map(
            params![
                cursor_source,
                cursor_source,
                cursor_session,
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
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .map_err(|error| error.to_string())?;
    let mut buckets = Vec::new();
    for row in rows {
        let (source_id, session_id, timezone_id, local_label, start, end) =
            row.map_err(|error| error.to_string())?;
        let scope = UsageScope::new(source_id, (!session_id.is_empty()).then_some(session_id))
            .map_err(str::to_owned)?;
        let start = u64::try_from(start).map_err(|_| "usage rollup bucket start is invalid")?;
        let end = u64::try_from(end).map_err(|_| "usage rollup bucket end is invalid")?;
        let bucket =
            TimeBucket::new(timezone_id, local_label, start, end).map_err(str::to_owned)?;
        buckets.push((scope, bucket));
    }
    Ok(buckets)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct UsageRollupVersionCursor {
    pub source_id: String,
    pub session_id: String,
    pub timezone_id: String,
    pub local_label: String,
    pub bucket_start_unix_ns: i64,
    pub bucket_end_unix_ns: i64,
    pub history_sequence: i64,
}

/// Drop one bounded page of superseded usage rollup versions. Cursor advances
/// over the table's primary key even for retained latest rows so cleanup is
/// resumable without an unbounded scan or delete.
pub(crate) fn cleanup_usage_rollup_versions_batch_in(
    tx: &Transaction<'_>,
    raw_floor: i64,
    cursor: Option<&UsageRollupVersionCursor>,
    limit: usize,
) -> Result<(Option<UsageRollupVersionCursor>, bool, usize), RollupError> {
    if limit == 0 {
        return Err("usage rollup version cleanup limit must be positive".into());
    }
    let limit =
        i64::try_from(limit).map_err(|_| "usage rollup version cleanup limit is invalid")?;
    let cursor_source = cursor.map(|value| value.source_id.as_str());
    let cursor_session = cursor.map(|value| value.session_id.as_str());
    let cursor_timezone = cursor.map(|value| value.timezone_id.as_str());
    let cursor_label = cursor.map(|value| value.local_label.as_str());
    let cursor_start = cursor.map(|value| value.bucket_start_unix_ns);
    let cursor_end = cursor.map(|value| value.bucket_end_unix_ns);
    let cursor_sequence = cursor.map(|value| value.history_sequence);
    let rows = {
        let mut statement = tx
            .prepare(
                "SELECT source_id, session_id, timezone_id, local_label,
                        bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
                 FROM agenturm_e06_usage_rollups
                 WHERE (?1 IS NULL OR
                        (source_id, session_id, timezone_id, local_label,
                         bucket_start_unix_ns, bucket_end_unix_ns, history_sequence)
                        > (?2, ?3, ?4, ?5, ?6, ?7, ?8))
                 ORDER BY source_id, session_id, timezone_id, local_label,
                          bucket_start_unix_ns, bucket_end_unix_ns, history_sequence
                 LIMIT ?9",
            )
            .map_err(|error| error.to_string())?;
        let mapped = statement
            .query_map(
                params![
                    cursor_source,
                    cursor_source,
                    cursor_session,
                    cursor_timezone,
                    cursor_label,
                    cursor_start,
                    cursor_end,
                    cursor_sequence,
                    limit
                ],
                |row| {
                    Ok(UsageRollupVersionCursor {
                        source_id: row.get(0)?,
                        session_id: row.get(1)?,
                        timezone_id: row.get(2)?,
                        local_label: row.get(3)?,
                        bucket_start_unix_ns: row.get(4)?,
                        bucket_end_unix_ns: row.get(5)?,
                        history_sequence: row.get(6)?,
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
                "SELECT MAX(history_sequence) FROM agenturm_e06_usage_rollups
                 WHERE source_id = ?1 AND session_id = ?2 AND timezone_id = ?3
                   AND local_label = ?4 AND bucket_start_unix_ns = ?5
                   AND bucket_end_unix_ns = ?6",
                params![
                    row.source_id,
                    row.session_id,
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
                "DELETE FROM agenturm_e06_usage_rollups
                 WHERE source_id = ?1 AND session_id = ?2 AND timezone_id = ?3
                   AND local_label = ?4 AND bucket_start_unix_ns = ?5
                   AND bucket_end_unix_ns = ?6 AND history_sequence = ?7",
                params![
                    row.source_id,
                    row.session_id,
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

const USAGE_LOCATOR_KEY_PREFIX: &str = "e06.usage_rollup_locator";
const MAX_ROLLUP_LOCATOR_TARGETS: usize = 64;
const MAX_ROLLUP_LOCATOR_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct UsageRollupLocator {
    pub source_id: String,
    pub event_id: String,
    pub revision: u32,
    pub targets: Vec<(UsageScope, TimeBucket)>,
}

pub(crate) fn usage_locator_key(source_id: &str, event_id: &str) -> String {
    format!(
        "{USAGE_LOCATOR_KEY_PREFIX}:{}:{source_id}:{event_id}",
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
        return Err("usage rollup locator identity is invalid".into());
    }
    Ok(())
}

fn validate_usage_locator(locator: &UsageRollupLocator) -> Result<(), RollupError> {
    validate_locator_identity(&locator.source_id, &locator.event_id)?;
    if locator.targets.len() > MAX_ROLLUP_LOCATOR_TARGETS {
        return Err("usage rollup locator exceeds its target bound".into());
    }
    for (scope, bucket) in &locator.targets {
        UsageScope::new(scope.source_id.clone(), scope.session_id.clone())
            .map_err(str::to_owned)?;
        bucket.validate().map_err(str::to_owned)?;
    }
    Ok(())
}

pub(crate) fn load_usage_locator_in(
    tx: &Transaction<'_>,
    source_id: &str,
    event_id: &str,
) -> Result<Option<UsageRollupLocator>, RollupError> {
    validate_locator_identity(source_id, event_id)?;
    let key = usage_locator_key(source_id, event_id);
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
        return Err("usage rollup locator exceeds its byte limit".into());
    }
    let locator: UsageRollupLocator =
        serde_json::from_str(&value).map_err(|_| "usage rollup locator is invalid".to_owned())?;
    validate_usage_locator(&locator)?;
    if locator.source_id != source_id || locator.event_id != event_id {
        return Err("usage rollup locator identity does not match its key".into());
    }
    Ok(Some(locator))
}

pub(crate) fn store_usage_locator_in(
    tx: &Transaction<'_>,
    locator: &UsageRollupLocator,
) -> Result<(), RollupError> {
    validate_usage_locator(locator)?;
    let value = serde_json::to_string(locator)
        .map_err(|_| "usage rollup locator serialization failed".to_owned())?;
    if value.len() > MAX_ROLLUP_LOCATOR_BYTES {
        return Err("usage rollup locator exceeds its byte limit".into());
    }
    let key = usage_locator_key(&locator.source_id, &locator.event_id);
    tx.execute(
        "INSERT INTO agenturm_store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

fn validate_storage_arguments(
    scope: &UsageScope,
    bucket: &TimeBucket,
    history_sequence: i64,
) -> Result<(), RollupError> {
    bucket.validate().map_err(str::to_owned)?;
    if history_sequence < 0 {
        return Err("usage rollup history watermark is invalid".into());
    }
    UsageScope::new(scope.source_id.clone(), scope.session_id.clone()).map_err(str::to_owned)?;
    Ok(())
}

fn load_latest_usage_state(
    connection: &Connection,
    scope: &UsageScope,
    bucket: &TimeBucket,
    at_or_before: Option<i64>,
) -> Result<Option<(i64, UsageRollup)>, RollupError> {
    let row: Option<(i64, i64, i64, i64, String)> = connection
        .query_row(
            "SELECT history_sequence, schema_version, coverage_complete,
                    details_expired, state_json
             FROM agenturm_e06_usage_rollups
             WHERE source_id = ?1 AND session_id = ?2 AND timezone_id = ?3
               AND local_label = ?4 AND bucket_start_unix_ns = ?5
               AND bucket_end_unix_ns = ?6
               AND (?7 IS NULL OR history_sequence <= ?7)
             ORDER BY history_sequence DESC LIMIT 1",
            params![
                scope.source_id,
                scope.session_id.as_deref().unwrap_or(""),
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
        if schema_version != USAGE_ROLLUP_SCHEMA_VERSION || json.len() > MAX_ROLLUP_STATE_BYTES {
            return Err("stored usage rollup has an unsupported schema or size".into());
        }
        let state: UsageRollup =
            serde_json::from_str(&json).map_err(|_| "stored usage rollup is invalid".to_owned())?;
        if complete != i64::from(state.coverage.complete)
            || usize::try_from(expired).ok() != Some(state.coverage.details_expired)
        {
            return Err("stored usage rollup coverage header does not match state".into());
        }
        Ok((sequence, state))
    })
    .transpose()
}

fn store_usage_state(
    connection: &Connection,
    state: &UsageRollup,
    history_sequence: i64,
) -> Result<(), RollupError> {
    // Persist contribution-derived coverage, but not ambiguous-overlap
    // coverage: that reason is recomputed from current contributions on read.
    let public = state.query();
    let mut stored_state = state.clone();
    stored_state.coverage = public.coverage.clone();
    clear_derived_reasons(&mut stored_state.coverage);
    let state_json = serde_json::to_string(&stored_state)
        .map_err(|_| "usage rollup serialization failed".to_owned())?;
    if state_json.len() > MAX_ROLLUP_STATE_BYTES {
        return Err("usage rollup exceeds its byte limit".into());
    }
    connection
        .execute(
            "INSERT INTO agenturm_e06_usage_rollups
                 (source_id, session_id, timezone_id, local_label,
                  bucket_start_unix_ns, bucket_end_unix_ns, history_sequence,
                  schema_version, coverage_complete, details_expired, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(source_id, session_id, timezone_id, local_label,
                         bucket_start_unix_ns, bucket_end_unix_ns, history_sequence)
             DO UPDATE SET schema_version = excluded.schema_version,
                           coverage_complete = excluded.coverage_complete,
                           details_expired = excluded.details_expired,
                           state_json = excluded.state_json",
            params![
                state.scope.source_id,
                state.scope.session_id.as_deref().unwrap_or(""),
                state.bucket.timezone_id(),
                state.bucket.local_label(),
                state.bucket.start_unix_ns() as i64,
                state.bucket.end_unix_ns() as i64,
                history_sequence,
                USAGE_ROLLUP_SCHEMA_VERSION,
                i64::from(stored_state.coverage.complete),
                stored_state.coverage.details_expired as i64,
                state_json,
            ],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn validate_stored_usage_state(
    state: &UsageRollup,
    scope: &UsageScope,
    bucket: &TimeBucket,
) -> Result<(), RollupError> {
    if state.scope != *scope
        || state.bucket != *bucket
        || state.details.len() > MAX_USAGE_ROLLUP_DETAILS
        || state.tombstones.len() > MAX_USAGE_ROLLUP_IDENTITIES
        || state.expired_keys.len() > MAX_USAGE_ROLLUP_IDENTITIES
        || state.details.iter().any(|(key, row)| {
            *key != record_key(&row.source_id, &row.event_id)
                || !record_in_scope(row, scope)
                || !bucket.contains(row.observed_at_unix_ns)
                || validate_record(row).is_err()
        })
        || state.tombstones.iter().any(|(key, row)| {
            *key != record_key(&row.source_id, &row.event_id)
                || (record_in_scope(row, scope) && bucket.contains(row.observed_at_unix_ns))
                || validate_record(row).is_err()
        })
    {
        return Err("stored usage rollup does not match its bucket identity".into());
    }
    Ok(())
}
