//! F01 deterministic retention eligibility classification.
//!
//! The classifier is a pure, bounded policy decision stage. It does not read
//! storage, advance the applied cutoff, or delete records. Preview and writer
//! integration supply typed observations and the same injected evaluation
//! clock; protected, unresolved, active, replay, and aggregation constraints
//! take precedence over age-based expiry.

use crate::evidence_protection::PinnedEvidence;
use crate::storage_profile::StorageCategory;
use crate::{ObservationKind, StoreError, StoredObservation, StoredScope};
use agenturm_kernel::ReadSnapshot;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Maximum number of candidate decisions returned for one bounded request.
pub const MAX_RETENTION_PLAN_DECISIONS: usize = 512;
/// Maximum age-policy cutoff accepted by SQLite's signed integer columns.
pub const MAX_RETENTION_CLOCK_NS: u64 = i64::MAX as u64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetentionPlanError {
    InvalidLimit,
    CandidateLimitExceeded,
    ClockOutOfRange,
}

impl fmt::Display for RetentionPlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit => write!(
                formatter,
                "retention plan decision limit must be between 1 and {MAX_RETENTION_PLAN_DECISIONS}"
            ),
            Self::CandidateLimitExceeded => write!(
                formatter,
                "retention plan candidates exceed the bounded decision limit"
            ),
            Self::ClockOutOfRange => write!(
                formatter,
                "retention plan evaluation clock or cutoff exceeds the SQLite time range"
            ),
        }
    }
}

impl std::error::Error for RetentionPlanError {}

/// One injected evaluation context shared by preview and writer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPlanContext {
    pub evaluated_at_unix_ns: u64,
    pub policy_revision: u32,
    pub applied_cutoff_unix_ns: u64,
    pub read_watermark: ReadSnapshot,
    /// Per-category age limits. Absent and `None` mean the category has no
    /// age-based expiry policy.
    pub age_limits_ns: BTreeMap<StorageCategory, Option<u64>>,
}

impl RetentionPlanContext {
    pub fn new(
        evaluated_at_unix_ns: u64,
        policy_revision: u32,
        applied_cutoff_unix_ns: u64,
        read_watermark: ReadSnapshot,
        age_limits_ns: BTreeMap<StorageCategory, Option<u64>>,
    ) -> Result<Self, RetentionPlanError> {
        if evaluated_at_unix_ns > MAX_RETENTION_CLOCK_NS
            || applied_cutoff_unix_ns > MAX_RETENTION_CLOCK_NS
        {
            return Err(RetentionPlanError::ClockOutOfRange);
        }
        Ok(Self {
            evaluated_at_unix_ns,
            policy_revision,
            applied_cutoff_unix_ns,
            read_watermark,
            age_limits_ns,
        })
    }

    /// Effective cutoff for one category. Protected categories never have an
    /// age cutoff. A rollback of the evaluation clock can lower the computed
    /// age cutoff, but the already applied cutoff remains the monotonic floor.
    pub fn category_cutoff_unix_ns(&self, category: StorageCategory) -> Option<u64> {
        if category.is_protected() {
            return None;
        }
        let age_limit = self.age_limits_ns.get(&category).copied().flatten()?;
        let age_cutoff = self.evaluated_at_unix_ns.saturating_sub(age_limit);
        Some(age_cutoff.max(self.applied_cutoff_unix_ns))
    }
}

/// Candidate age source. Unknown-time neutral discovery is aged by its batch
/// admission time, matching `retention::observation_age_time`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionAge {
    Observed(u64),
    NeutralDiscoveryAdmission(u64),
    Unknown,
}

impl RetentionAge {
    pub fn from_observation(
        observation: &StoredObservation,
        observed_at_unix_ns: i64,
        admitted_at_unix_ns: i64,
    ) -> Self {
        let neutral_discovery = observation.observed_at_unix_ns == 0
            && observation.revision == 0
            && observation.identity.scope == StoredScope::Session
            && observation.identity.turn_id.is_none()
            && observation.identity.operation_id.is_none()
            && matches!(
                &observation.kind,
                ObservationKind::Activity { category } if category == "session_discovered"
            );
        let observed = u64::try_from(observed_at_unix_ns).ok();
        if neutral_discovery && observed_at_unix_ns == 0 {
            return u64::try_from(admitted_at_unix_ns)
                .ok()
                .filter(|value| *value > 0)
                .map(Self::NeutralDiscoveryAdmission)
                .unwrap_or(Self::Unknown);
        }
        match observed {
            Some(value) => Self::Observed(value),
            None => Self::Unknown,
        }
    }

    fn effective_time_unix_ns(self) -> Option<u64> {
        match self {
            Self::Observed(value) | Self::NeutralDiscoveryAdmission(value) => Some(value),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionKind {
    SavedTask,
    PendingRequest,
    PinnedEvidence,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionProtection {
    Clear,
    Protected(ProtectionKind),
    Unresolved,
}

/// Bounded typed facts read in the same connection/transaction as classification.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RetentionFactSnapshot {
    active_sessions: BTreeSet<(String, String)>,
    incomplete_aggregate_sources: BTreeSet<String>,
    incomplete_aggregate_sessions: BTreeSet<(String, String)>,
    incomplete_summary_sources: BTreeSet<String>,
    incomplete_summary_sessions: BTreeSet<(String, String)>,
}

impl RetentionFactSnapshot {
    pub(crate) fn active_session(&self, source_id: &str, session_id: &str) -> bool {
        self.active_sessions
            .contains(&(source_id.to_owned(), session_id.to_owned()))
    }

    pub(crate) fn aggregate_complete(&self, source_id: &str, session_id: Option<&str>) -> bool {
        if self.incomplete_aggregate_sources.contains(source_id) {
            return false;
        }
        match session_id {
            Some(session_id) => !self
                .incomplete_aggregate_sessions
                .contains(&(source_id.to_owned(), session_id.to_owned())),
            None => !self
                .incomplete_aggregate_sessions
                .iter()
                .any(|(source, _)| source == source_id),
        }
    }

    pub(crate) fn summary_coverage_complete(
        &self,
        source_id: &str,
        session_id: Option<&str>,
    ) -> bool {
        if self.incomplete_summary_sources.contains(source_id) {
            return false;
        }
        match session_id {
            Some(session_id) => !self
                .incomplete_summary_sessions
                .contains(&(source_id.to_owned(), session_id.to_owned())),
            None => !self
                .incomplete_summary_sessions
                .iter()
                .any(|(source, _)| source == source_id),
        }
    }
}

fn optional_table_exists(connection: &Connection, table: &str) -> Result<bool, StoreError> {
    let exists: i64 = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?;
    Ok(exists != 0)
}

/// Reads bounded, fail-closed retention facts from the classifying connection.
pub(crate) fn read_retention_fact_snapshot(
    connection: &Connection,
) -> Result<RetentionFactSnapshot, StoreError> {
    let mut facts = RetentionFactSnapshot::default();
    let mut lifecycle = connection.prepare(
        "SELECT o.source_id, o.session_id, json_extract(o.kind_json, '$.state')
         FROM agenturm_observations o
         LEFT JOIN agenturm_history_batches h ON h.request_id = o.request_id
         WHERE o.session_id IS NOT NULL
           AND json_extract(o.kind_json, '$.kind') = 'lifecycle'
           AND NOT EXISTS (
               SELECT 1 FROM agenturm_observations o2
               LEFT JOIN agenturm_history_batches h2 ON h2.request_id = o2.request_id
               WHERE o2.source_id = o.source_id AND o2.session_id = o.session_id
                 AND o2.worker_id IS o.worker_id AND o2.turn_id IS o.turn_id
                 AND json_extract(o2.kind_json, '$.kind') = 'lifecycle'
                 AND (COALESCE(h2.sequence, -1), o2.revision, o2.event_id)
                   > (COALESCE(h.sequence, -1), o.revision, o.event_id)
           )
         ORDER BY o.source_id, o.session_id
         LIMIT 513",
    )?;
    let rows = lifecycle.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut lifecycle_count = 0usize;
    for row in rows {
        lifecycle_count += 1;
        if lifecycle_count > MAX_RETENTION_PLAN_DECISIONS {
            return Err(StoreError::Invalid(
                "active-session retention facts exceed their bound",
            ));
        }
        let (source_id, session_id, state) = row?;
        let Some(state) = state else {
            return Err(StoreError::Invalid(
                "session lifecycle retention facts are malformed",
            ));
        };
        if matches!(state.as_str(), "running" | "claimed" | "paused") {
            facts.active_sessions.insert((source_id, session_id));
        }
    }

    if optional_table_exists(connection, "agenturm_e06_usage_rollups")? {
        let mut statement = connection.prepare(
            "SELECT source_id, session_id FROM agenturm_e06_usage_rollups
             WHERE coverage_complete = 0 ORDER BY source_id, session_id LIMIT 513",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut count = 0usize;
        for row in rows {
            count += 1;
            if count > MAX_RETENTION_PLAN_DECISIONS {
                return Err(StoreError::Invalid(
                    "aggregate retention facts exceed their bound",
                ));
            }
            let (source_id, session_id) = row?;
            facts
                .incomplete_aggregate_sessions
                .insert((source_id, session_id));
        }
    }
    if optional_table_exists(connection, "agenturm_e06_host_rollups")? {
        let mut statement = connection.prepare(
            "SELECT source_id FROM agenturm_e06_host_rollups
             WHERE coverage_complete = 0 ORDER BY source_id LIMIT 513",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut count = 0usize;
        for row in rows {
            count += 1;
            if count > MAX_RETENTION_PLAN_DECISIONS {
                return Err(StoreError::Invalid(
                    "aggregate retention facts exceed their bound",
                ));
            }
            facts.incomplete_aggregate_sources.insert(row?);
        }
    }
    if optional_table_exists(connection, "agenturm_work_summaries")? {
        let mut statement = connection.prepare(
            "SELECT source_id, session_id, coverage_json FROM agenturm_work_summaries
             WHERE coverage_json IS NOT NULL ORDER BY source_id, session_id LIMIT 513",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut count = 0usize;
        for row in rows {
            count += 1;
            if count > MAX_RETENTION_PLAN_DECISIONS {
                return Err(StoreError::Invalid(
                    "work-summary retention facts exceed their bound",
                ));
            }
            let (source_id, session_id, coverage_json) = row?;
            let coverage: agenturm_kernel::work_summary::EvidenceCoverage =
                serde_json::from_str(&coverage_json)?;
            if coverage.state != agenturm_kernel::work_summary::CoverageState::Complete
                || coverage.page_truncated
                || coverage.collection_truncated
            {
                facts
                    .incomplete_summary_sessions
                    .insert((source_id, session_id));
            }
        }
    }
    Ok(facts)
}

/// Shared category mapping for observations and storage policy.
pub(crate) fn retention_category_for_kind(kind: &ObservationKind) -> Option<StorageCategory> {
    Some(match kind {
        ObservationKind::SessionStarted
        | ObservationKind::SessionEnded
        | ObservationKind::Activity { .. }
        | ObservationKind::Tool { .. }
        | ObservationKind::FileEdit(_)
        | ObservationKind::FileChange(_)
        | ObservationKind::McpCall { .. }
        | ObservationKind::PermissionDecision(_)
        | ObservationKind::Lifecycle { .. }
        | ObservationKind::Check { .. }
        | ObservationKind::PullRequestRaised { .. }
        | ObservationKind::Relationship { .. }
        | ObservationKind::WorkerSpawn(_)
        | ObservationKind::WorkerLaunch(_)
        | ObservationKind::Message { .. }
        | ObservationKind::Diagnostic { .. }
        | ObservationKind::NativeRequest(_)
        | ObservationKind::InternalReview(_)
        | ObservationKind::ArtifactRevision(_) => StorageCategory::Operations,
        ObservationKind::TraceSpan(_)
        | ObservationKind::TraceProgress(_)
        | ObservationKind::OtlpActivityLog(_)
        | ObservationKind::OtlpErrorLog(_)
        | ObservationKind::MetricPoint(_)
        | ObservationKind::MetricDescriptor(_) => StorageCategory::Telemetry,
        ObservationKind::HostSample(_) => StorageCategory::HostDetail,
        ObservationKind::TraceSpanSummary(_) => StorageCategory::Summaries,
        ObservationKind::Usage { .. }
        | ObservationKind::CreditUsage { .. }
        | ObservationKind::ReportedCost(_)
        | ObservationKind::SpanTokenUsage(_) => StorageCategory::DailyTotals,
    })
}

/// Scope anchor used to match saved tasks, pending requests, or pins to a row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RetentionAnchor {
    pub(crate) source_id: String,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
}

impl RetentionAnchor {
    fn matches(
        &self,
        source_id: &str,
        session_id: Option<&str>,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> bool {
        self.source_id == source_id
            && self.session_id == session_id.unwrap_or_default()
            && if self.worker_id.is_none() && self.turn_id.is_none() {
                true
            } else {
                worker_id == self.worker_id.as_deref() && turn_id == self.turn_id.as_deref()
            }
    }
}

/// Writer-side protection snapshot loaded under the same writer lease.
#[derive(Clone, Debug, Default)]
pub(crate) struct RetentionProtectionSnapshot {
    pub(crate) saved_anchors: Vec<RetentionAnchor>,
    pub(crate) pending_sessions: BTreeSet<(String, String)>,
    pub(crate) pins: Vec<PinnedEvidence>,
    pub(crate) verified: bool,
}

impl RetentionProtectionSnapshot {
    pub(crate) fn protection_for(
        &self,
        source_id: &str,
        session_id: Option<&str>,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
        event_id: &str,
        revision: u32,
    ) -> RetentionProtection {
        if self
            .saved_anchors
            .iter()
            .any(|anchor| anchor.matches(source_id, session_id, worker_id, turn_id))
        {
            return RetentionProtection::Protected(ProtectionKind::SavedTask);
        }
        if session_id.is_some_and(|session| {
            self.pending_sessions
                .contains(&(source_id.to_owned(), session.to_owned()))
        }) {
            return RetentionProtection::Protected(ProtectionKind::PendingRequest);
        }
        if self.pins.iter().any(|pin| {
            pin.event_id == event_id
                && pin.revision == revision
                && RetentionAnchor {
                    source_id: pin.anchor.harness_id.as_str().to_owned(),
                    session_id: pin.anchor.session_id.clone(),
                    worker_id: pin.anchor.worker_id.clone(),
                    turn_id: pin.anchor.turn_id.clone(),
                }
                .matches(source_id, session_id, worker_id, turn_id)
        }) {
            return RetentionProtection::Protected(ProtectionKind::PinnedEvidence);
        }
        if self.verified {
            RetentionProtection::Clear
        } else {
            RetentionProtection::Unresolved
        }
    }
}

/// Bounded pending-request protection read from the classifying connection.
pub(crate) fn load_writer_pending_sessions(
    connection: &Connection,
) -> Result<BTreeSet<(String, String)>, StoreError> {
    const PAGE_LIMIT: usize = 128;
    const MAX_PAGES: usize = 8;
    let mut sessions = BTreeSet::new();
    let mut after = None;
    let mut snapshot_id = None;
    for _ in 0..MAX_PAGES {
        let query = crate::request_index_page::RequestQuery {
            source_id: None,
            session_id: None,
            snapshot_id,
            after: after.clone(),
            limit: PAGE_LIMIT,
        };
        let Some(page) =
            crate::request_index_page::query_pending_requests_in(connection, &query, None)?
        else {
            return Err(StoreError::Invalid(
                "pending-request index is not ready for this snapshot",
            ));
        };
        if let Some(expected) = snapshot_id {
            if page.snapshot_id != expected {
                return Err(StoreError::Invalid(
                    "pending-request snapshot changed during verification",
                ));
            }
        } else {
            snapshot_id = Some(page.snapshot_id);
        }
        if page.partial {
            return Err(StoreError::Invalid("pending-request protection is partial"));
        }
        for row in &page.pending {
            sessions.insert((
                row.owner.harness_id.as_str().to_owned(),
                row.owner.session_id.clone(),
            ));
        }
        if let Some(next) = page.next {
            after = Some(next);
        } else {
            return Ok(sessions);
        }
    }
    Err(StoreError::Invalid(
        "pending-request protection exceeded its page budget",
    ))
}

/// Typed candidate facts for one retention decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionCandidate {
    pub category: StorageCategory,
    pub age: RetentionAge,
    pub estimated_bytes: u64,
    pub protection: RetentionProtection,
    pub active_turn: bool,
    pub mandatory_replay_key: bool,
    pub aggregate_complete: bool,
    pub summary_coverage_complete: bool,
    pub compression_eligible: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionDisposition {
    Protected(ProtectionKind),
    UnresolvedProtection,
    Active,
    MandatoryReplay,
    NeedsVerifiedAggregation,
    EligibleExpiration,
    EligibleCompression,
    Retain,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionDecision {
    pub category: StorageCategory,
    pub disposition: RetentionDisposition,
    pub estimated_bytes: u64,
    pub effective_time_unix_ns: Option<u64>,
    pub cutoff_unix_ns: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionPlan {
    pub policy_revision: u32,
    pub evaluated_at_unix_ns: u64,
    pub applied_cutoff_unix_ns: u64,
    pub read_watermark: ReadSnapshot,
    pub decisions: Vec<RetentionDecision>,
}

/// Classifies at most `limit` candidates under one injected context. The
/// precedence is protected/unresolved, active turn, mandatory replay,
/// verified aggregation/summary coverage, eligible expiration, eligible
/// compression, then retain.
pub fn classify_bounded(
    context: &RetentionPlanContext,
    candidates: &[RetentionCandidate],
    limit: usize,
) -> Result<RetentionPlan, RetentionPlanError> {
    if !(1..=MAX_RETENTION_PLAN_DECISIONS).contains(&limit) {
        return Err(RetentionPlanError::InvalidLimit);
    }
    if candidates.len() > limit {
        return Err(RetentionPlanError::CandidateLimitExceeded);
    }
    let decisions = candidates
        .iter()
        .map(|candidate| classify_candidate(context, candidate))
        .collect();
    Ok(RetentionPlan {
        policy_revision: context.policy_revision,
        evaluated_at_unix_ns: context.evaluated_at_unix_ns,
        applied_cutoff_unix_ns: context.applied_cutoff_unix_ns,
        read_watermark: context.read_watermark,
        decisions,
    })
}

fn classify_candidate(
    context: &RetentionPlanContext,
    candidate: &RetentionCandidate,
) -> RetentionDecision {
    let cutoff = context.category_cutoff_unix_ns(candidate.category);
    let effective_time = candidate.age.effective_time_unix_ns();
    let decision = |disposition, effective_time, cutoff| RetentionDecision {
        category: candidate.category,
        disposition,
        estimated_bytes: candidate.estimated_bytes,
        effective_time_unix_ns: effective_time,
        cutoff_unix_ns: cutoff,
    };
    match candidate.protection {
        RetentionProtection::Protected(kind) => {
            return decision(RetentionDisposition::Protected(kind), None, None);
        }
        RetentionProtection::Unresolved => {
            return decision(RetentionDisposition::UnresolvedProtection, None, None);
        }
        RetentionProtection::Clear => {}
    }
    if candidate.active_turn {
        return decision(RetentionDisposition::Active, effective_time, cutoff);
    }
    if candidate.mandatory_replay_key {
        return decision(
            RetentionDisposition::MandatoryReplay,
            effective_time,
            cutoff,
        );
    }
    if !candidate.aggregate_complete || !candidate.summary_coverage_complete {
        return decision(
            RetentionDisposition::NeedsVerifiedAggregation,
            effective_time,
            cutoff,
        );
    }
    let expired = match (cutoff, effective_time) {
        (Some(cutoff), Some(effective_time)) => effective_time < cutoff,
        _ => false,
    };
    if expired {
        return decision(
            RetentionDisposition::EligibleExpiration,
            effective_time,
            cutoff,
        );
    }
    if candidate.compression_eligible {
        return decision(
            RetentionDisposition::EligibleCompression,
            effective_time,
            cutoff,
        );
    }
    decision(RetentionDisposition::Retain, effective_time, cutoff)
}

// F01 retention eligibility classification contract tests.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_profile::StorageCategory;
    use crate::{ObservationIdentity, ObservationKind, StoredObservation, StoredScope};
    use agenturm_kernel::ReadSnapshot;
    use std::collections::BTreeMap;

    fn context(evaluated_at: u64, applied_cutoff: u64, age_limit: u64) -> RetentionPlanContext {
        let mut limits = BTreeMap::new();
        limits.insert(StorageCategory::Operations, Some(age_limit));
        RetentionPlanContext::new(
            evaluated_at,
            7,
            applied_cutoff,
            ReadSnapshot::from(42),
            limits,
        )
        .unwrap()
    }

    fn candidate(age: RetentionAge) -> RetentionCandidate {
        RetentionCandidate {
            category: StorageCategory::Operations,
            age,
            estimated_bytes: 128,
            protection: RetentionProtection::Clear,
            active_turn: false,
            mandatory_replay_key: false,
            aggregate_complete: true,
            summary_coverage_complete: true,
            compression_eligible: false,
        }
    }

    fn classify_one(
        context: &RetentionPlanContext,
        candidate: &RetentionCandidate,
    ) -> RetentionDecision {
        let plan = classify_bounded(context, std::slice::from_ref(candidate), 1).unwrap();
        assert_eq!(plan.decisions.len(), 1);
        plan.decisions[0].clone()
    }

    #[test]
    fn v2_f01_clock_equal_cutoff_survives_one_tick_older_expires() {
        let context = context(1_000, 0, 100);
        let boundary = classify_one(&context, &candidate(RetentionAge::Observed(900)));
        assert_eq!(boundary.disposition, RetentionDisposition::Retain);
        assert_eq!(boundary.effective_time_unix_ns, Some(900));
        assert_eq!(boundary.cutoff_unix_ns, Some(900));

        let expired = classify_one(&context, &candidate(RetentionAge::Observed(899)));
        assert_eq!(
            expired.disposition,
            RetentionDisposition::EligibleExpiration
        );
        assert_eq!(expired.estimated_bytes, 128);
    }

    #[test]
    fn v2_f01_neutral_discovery_uses_admission_time() {
        let context = context(1_000, 0, 100);
        let mut observation = StoredObservation {
            event_id: "neutral".into(),
            revision: 0,
            identity: ObservationIdentity {
                scope: StoredScope::Session,
                session_id: Some("session".into()),
                worker_id: None,
                turn_id: None,
                operation_id: None,
            },
            observed_at_unix_ns: 0,
            kind: ObservationKind::Activity {
                category: "session_discovered".into(),
            },
        };
        let age = RetentionAge::from_observation(&observation, 0, 850);
        assert_eq!(age, RetentionAge::NeutralDiscoveryAdmission(850));
        assert_eq!(
            classify_one(&context, &candidate(age)).disposition,
            RetentionDisposition::EligibleExpiration
        );
        assert_eq!(
            classify_one(
                &context,
                &candidate(RetentionAge::from_observation(&observation, 0, 900))
            )
            .disposition,
            RetentionDisposition::Retain
        );

        // Observed timestamps win, while a non-neutral zero timestamp is not
        // silently aged by its batch admission time.
        observation.revision = 1;
        assert_eq!(
            RetentionAge::from_observation(&observation, 0, 1),
            RetentionAge::Observed(0)
        );
        observation.revision = 0;
        observation.kind = ObservationKind::Activity {
            category: "tool_call".into(),
        };
        assert_eq!(
            RetentionAge::from_observation(&observation, 0, 1),
            RetentionAge::Observed(0)
        );
    }

    #[test]
    fn v2_f01_protected_pin_or_unresolved_sidecar_wins_over_age() {
        let context = context(1_000, 0, 100);
        let mut old = candidate(RetentionAge::Observed(1));
        for protection in [
            RetentionProtection::Protected(ProtectionKind::SavedTask),
            RetentionProtection::Protected(ProtectionKind::PendingRequest),
            RetentionProtection::Protected(ProtectionKind::PinnedEvidence),
        ] {
            old.protection = protection;
            old.active_turn = true;
            old.mandatory_replay_key = true;
            old.aggregate_complete = false;
            let decision = classify_one(&context, &old);
            assert!(matches!(
                decision.disposition,
                RetentionDisposition::Protected(_)
            ));
            assert_eq!(decision.effective_time_unix_ns, None);
            assert_eq!(decision.cutoff_unix_ns, None);
        }

        // An unresolved protection state fails closed before every other rule.
        old.protection = RetentionProtection::Unresolved;
        let decision = classify_one(&context, &old);
        assert_eq!(
            decision.disposition,
            RetentionDisposition::UnresolvedProtection
        );
        assert_eq!(decision.effective_time_unix_ns, None);
        assert_eq!(decision.estimated_bytes, 128);
    }

    #[test]
    fn v2_f01_active_in_flight_turn_is_retained() {
        let context = context(1_000, 0, 100);
        let mut in_flight = candidate(RetentionAge::Observed(1));
        in_flight.active_turn = true;
        in_flight.mandatory_replay_key = true;
        in_flight.aggregate_complete = false;
        let decision = classify_one(&context, &in_flight);
        assert_eq!(decision.disposition, RetentionDisposition::Active);
        assert_eq!(decision.effective_time_unix_ns, Some(1));
        assert_eq!(decision.cutoff_unix_ns, Some(900));
    }

    #[test]
    fn v2_f01_rollup_incomplete_aggregate_or_summary_defers_expiry() {
        let context = context(1_000, 0, 100);
        let mut incomplete_aggregate = candidate(RetentionAge::Observed(1));
        incomplete_aggregate.aggregate_complete = false;
        incomplete_aggregate.summary_coverage_complete = false;
        assert_eq!(
            classify_one(&context, &incomplete_aggregate).disposition,
            RetentionDisposition::NeedsVerifiedAggregation
        );

        let mut incomplete_summary = candidate(RetentionAge::Observed(1));
        incomplete_summary.summary_coverage_complete = false;
        assert_eq!(
            classify_one(&context, &incomplete_summary).disposition,
            RetentionDisposition::NeedsVerifiedAggregation
        );
    }

    #[test]
    fn v2_f01_replay_mandatory_key_cannot_expire() {
        let context = context(1_000, 0, 100);
        let mut replay = candidate(RetentionAge::Observed(1));
        replay.mandatory_replay_key = true;
        replay.aggregate_complete = false;
        assert_eq!(
            classify_one(&context, &replay).disposition,
            RetentionDisposition::MandatoryReplay
        );
        assert_eq!(
            classify_one(&context, &candidate(RetentionAge::Unknown)).disposition,
            RetentionDisposition::Retain
        );
    }

    #[test]
    fn v2_f01_rollback_clock_cannot_move_applied_cutoff_backwards() {
        let advanced = context(1_000, 950, 100);
        let decision = classify_one(&advanced, &candidate(RetentionAge::Observed(949)));
        assert_eq!(decision.cutoff_unix_ns, Some(950));
        assert_eq!(
            decision.disposition,
            RetentionDisposition::EligibleExpiration
        );

        // Clock rollback recomputes a lower age cutoff, but the applied
        // cutoff remains the floor.
        let rolled_back = context(920, 950, 100);
        assert_eq!(
            classify_one(&rolled_back, &candidate(RetentionAge::Observed(930))).disposition,
            RetentionDisposition::EligibleExpiration
        );
        let boundary = classify_one(&rolled_back, &candidate(RetentionAge::Observed(950)));
        assert_eq!(boundary.cutoff_unix_ns, Some(950));
        assert_eq!(boundary.disposition, RetentionDisposition::Retain);
        assert_eq!(
            classify_one(&rolled_back, &candidate(RetentionAge::Observed(949))).disposition,
            RetentionDisposition::EligibleExpiration
        );

        // Only a later evaluation beyond the applied cutoff advances it.
        let later = context(1_051, 950, 100);
        assert_eq!(
            classify_one(&later, &candidate(RetentionAge::Observed(950))).cutoff_unix_ns,
            Some(951)
        );
    }

    #[test]
    fn v2_f01_preview_unchanged_inputs_yield_identical_eligibility() {
        let context = context(1_000, 0, 100);
        let mut protected = candidate(RetentionAge::Observed(1));
        protected.protection = RetentionProtection::Protected(ProtectionKind::PinnedEvidence);
        let mut compression = candidate(RetentionAge::Observed(901));
        compression.compression_eligible = true;
        let candidates = vec![
            candidate(RetentionAge::Observed(899)),
            candidate(RetentionAge::Observed(900)),
            protected,
            candidate(RetentionAge::Unknown),
            compression,
            candidate(RetentionAge::Observed(1)),
        ];
        let first = classify_bounded(&context, &candidates, candidates.len()).unwrap();
        let second = classify_bounded(&context, &candidates, candidates.len()).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.policy_revision, 7);
        assert_eq!(first.evaluated_at_unix_ns, 1_000);
        assert_eq!(first.read_watermark, ReadSnapshot::from(42));
        assert_eq!(first.decisions.len(), candidates.len());
        assert_eq!(
            first.decisions[0].disposition,
            RetentionDisposition::EligibleExpiration
        );
        assert_eq!(first.decisions[1].disposition, RetentionDisposition::Retain);
        assert!(matches!(
            first.decisions[2].disposition,
            RetentionDisposition::Protected(_)
        ));
        assert_eq!(first.decisions[3].disposition, RetentionDisposition::Retain);
        assert_eq!(
            first.decisions[4].disposition,
            RetentionDisposition::EligibleCompression
        );
        assert_eq!(
            first.decisions[5].disposition,
            RetentionDisposition::EligibleExpiration
        );

        let empty = classify_bounded(&context, &[], 0);
        assert!(matches!(empty, Err(RetentionPlanError::InvalidLimit)));
        let too_many = classify_bounded(&context, &candidates, 1);
        assert!(matches!(
            too_many,
            Err(RetentionPlanError::CandidateLimitExceeded)
        ));
    }
}
