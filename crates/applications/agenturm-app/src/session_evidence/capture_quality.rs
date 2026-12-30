//! Bounded per-source and per-run capture-quality projection.
//!
//! This module maps already retained evidence and existing collector/source
//! diagnostics into the shared [`agenturm_kernel::evidence_contracts`]
//! capture-quality contract plus scoped metric rows. It never reads native
//! provider content, never probes a source, never writes a grant and never
//! claims complete history from a bounded page or capped discovery scan.
//!
//! Inputs are deliberately provider-neutral:
//! - admitted observations from one loaded page, with newest revisions winning;
//! - existing kernel [`Snapshot`] failures and backfill progress;
//! - existing collector discovery coverage (`outside_window`, `outside_cap`,
//!   `scan_partial`, `handles_partial`);
//! - explicit per-source capture-policy/capability diagnostics supplied by the
//!   caller. Missing diagnostics stay [`SourceClassAvailability::Unknown`] and
//!   are never inferred from the absence of an event.
//!
//! Source diagnostics are kept separate from agent failures: a `failed`
//! lifecycle observation counts as agent failure evidence, not as a capture
//! limitation. Source-scoped gap/unsupported diagnostics lower capture
//! coverage only. `Unsupported` classes carry `NotApplicable` counts, never a
//! zero observation count.

#![allow(dead_code)] // Wired into collection diagnostics in ER-10.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::evidence_contracts::{
    CaptureClass, CaptureClassCoverage, CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
    MAX_CAPTURE_REASONS,
};
use agenturm_kernel::work_summary::{
    CoverageReason, CoverageState, EvidenceCoverage, SummaryValue,
};
use agenturm_kernel::{
    BackfillState, ExtensionFailure, ExtensionId, ExtensionStage, Observation, ObservationKind,
    ObservationScope, ReadSnapshot, Snapshot,
};

use crate::discovery::DiscoveryCoverage;

pub(crate) const MAX_CAPTURE_SOURCES: usize = 32;
pub(crate) const MAX_CAPTURE_RUN_SCOPES: usize = 64;

const CAPTURE_CLASSES: [CaptureClass; 6] = [
    CaptureClass::Prompts,
    CaptureClass::Commands,
    CaptureClass::Checks,
    CaptureClass::ReportedEdits,
    CaptureClass::DelegatedWorkerLinks,
    CaptureClass::RevisionLinks,
];

/// Explicit source capability/capture-policy state for one evidence class.
/// These are diagnostics supplied by existing source/capability owners, not
/// observations and not assumptions derived from missing events.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SourceClassAvailability {
    Supported,
    MetadataOnly,
    Unsupported,
    Unavailable,
    #[default]
    Unknown,
}

/// One explicit per-class source diagnostic plus an optional reported
/// denominator for the exact source scope.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SourceClassDiagnostic {
    pub availability: SourceClassAvailability,
    pub expected: Option<u64>,
}

impl SourceClassDiagnostic {
    pub(crate) const fn new(availability: SourceClassAvailability) -> Self {
        Self {
            availability,
            expected: None,
        }
    }

    pub(crate) const fn supported() -> Self {
        Self::new(SourceClassAvailability::Supported)
    }

    pub(crate) const fn metadata_only() -> Self {
        Self::new(SourceClassAvailability::MetadataOnly)
    }

    pub(crate) const fn unsupported() -> Self {
        Self::new(SourceClassAvailability::Unsupported)
    }

    pub(crate) const fn unavailable() -> Self {
        Self::new(SourceClassAvailability::Unavailable)
    }

    pub(crate) const fn unknown() -> Self {
        Self::new(SourceClassAvailability::Unknown)
    }

    pub(crate) const fn with_expected(mut self, expected: u64) -> Self {
        self.expected = Some(expected);
        self
    }
}

/// Existing collector/source diagnostics for one source ID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureSourceDiagnostics {
    pub source_id: ExtensionId,
    pub collector_delayed: bool,
    pub permission_denied: bool,
    pub classes: BTreeMap<CaptureClass, SourceClassDiagnostic>,
}

impl CaptureSourceDiagnostics {
    pub(crate) fn new(source_id: ExtensionId) -> Self {
        Self {
            source_id,
            collector_delayed: false,
            permission_denied: false,
            classes: BTreeMap::new(),
        }
    }

    pub(crate) fn delayed(mut self) -> Self {
        self.collector_delayed = true;
        self
    }

    pub(crate) fn permission_denied(mut self) -> Self {
        self.permission_denied = true;
        self
    }

    pub(crate) fn with_class(
        mut self,
        class: CaptureClass,
        diagnostic: SourceClassDiagnostic,
    ) -> Self {
        self.classes.insert(class, diagnostic);
        self
    }
}

/// Projection input beyond the existing kernel snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CaptureDiagnostics {
    pub sources: Vec<CaptureSourceDiagnostics>,
    pub discovery: Option<DiscoveryCoverage>,
    pub collection_truncated: bool,
    pub retained_observations: Option<u64>,
    pub receipt_sequence: Option<u64>,
}

/// Explicit scan/page bounds for one projection. Every count in the report is
/// bounded by these values; a loaded-page percentage is never presented as a
/// complete-history percentage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CaptureQualityBounds {
    pub snapshot_id: ReadSnapshot,
    pub observations_loaded: usize,
    pub observations_scanned: usize,
    pub superseded_observations: usize,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub sources_seen: usize,
    pub sources_scanned: usize,
    pub sources_truncated: bool,
    pub run_scopes_seen: usize,
    pub run_scopes_scanned: usize,
    pub run_scopes_truncated: bool,
    pub max_run_scopes: usize,
    pub discovery: Option<DiscoveryCoverage>,
    pub retained_observations: Option<u64>,
    pub receipt_sequence: Option<u64>,
}

impl CaptureQualityBounds {
    pub(crate) fn is_truncated(&self) -> bool {
        self.page_truncated
            || self.collection_truncated
            || self.sources_truncated
            || self.run_scopes_truncated
            || self.discovery.is_some_and(|discovery| {
                discovery.outside_window > 0
                    || discovery.outside_cap > 0
                    || discovery.scan_partial
                    || discovery.handles_partial
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CapturePercentBasis {
    /// Numerator counts only the loaded page; earlier observations may exist.
    LoadedPageBoundedScan,
    /// Denominator is an explicitly reported total for the loaded scope.
    ReportedScopeTotal,
    /// Complete bounded scan of the supplied page; never global native history.
    CompleteBoundedScan,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CapturePercent {
    pub value: u8,
    pub numerator: u64,
    pub denominator: u64,
    pub basis: CapturePercentBasis,
}

impl CapturePercent {
    pub(crate) fn label(&self) -> String {
        match self.basis {
            CapturePercentBasis::LoadedPageBoundedScan => {
                format!("{}% of loaded page (bounded scan)", self.value)
            }
            CapturePercentBasis::ReportedScopeTotal => {
                format!("{}% of reported total for scope", self.value)
            }
            CapturePercentBasis::CompleteBoundedScan => {
                format!(
                    "{}% of complete bounded scan (not global history)",
                    self.value
                )
            }
        }
    }
}

/// Coverage context carried by every metric row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureMetricCoverage {
    pub scope_state: CaptureState,
    pub evidence_state: CoverageState,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub coverage_reasons: Vec<CaptureReason>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureQualityMetric {
    pub scope: CaptureScope,
    pub class: CaptureClass,
    pub state: CaptureState,
    pub observed: SummaryValue<u64>,
    pub expected: SummaryValue<u64>,
    pub reasons: Vec<CaptureReason>,
    pub coverage: CaptureMetricCoverage,
    pub percent: Option<CapturePercent>,
}

/// Bounded per-source and per-run capture-quality report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CaptureQualityReport {
    pub sources: Vec<CaptureCoverage>,
    pub runs: Vec<CaptureCoverage>,
    pub metrics: Vec<CaptureQualityMetric>,
    pub bounds: CaptureQualityBounds,
}

impl CaptureQualityReport {
    pub(crate) fn source(&self, source_id: &ExtensionId) -> Option<&CaptureCoverage> {
        self.sources.iter().find(|coverage| {
            coverage.scope.source_id == *source_id && coverage.scope.session_id.is_none()
        })
    }

    pub(crate) fn run(
        &self,
        source_id: &ExtensionId,
        session_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> Option<&CaptureCoverage> {
        let worker_id = clean_optional(worker_id);
        let turn_id = clean_optional(turn_id);
        self.runs.iter().find(|coverage| {
            coverage.scope.source_id == *source_id
                && coverage.scope.session_id.as_deref() == Some(session_id)
                && clean_optional(coverage.scope.worker_id.as_deref()) == worker_id
                && clean_optional(coverage.scope.turn_id.as_deref()) == turn_id
        })
    }

    pub(crate) fn metric(
        &self,
        scope: &CaptureScope,
        class: CaptureClass,
    ) -> Option<&CaptureQualityMetric> {
        self.metrics
            .iter()
            .find(|metric| metric.scope == *scope && metric.class == class)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ScopeFlags {
    collector_delayed: bool,
    permission_denied: bool,
    source_read_failed: bool,
    source_unavailable: bool,
    backfill_limited: bool,
    collection_limited: bool,
}

impl ScopeFlags {
    fn collection_truncated(self) -> bool {
        self.collector_delayed
            || self.permission_denied
            || self.source_read_failed
            || self.source_unavailable
            || self.backfill_limited
            || self.collection_limited
    }

    fn any_limitation(self, page_truncated: bool) -> bool {
        page_truncated || self.collection_truncated()
    }

    fn append_limitation_reasons(self, page_truncated: bool, out: &mut Vec<CaptureReason>) {
        if self.source_read_failed {
            add_reason(out, CaptureReason::SourceReadFailed);
        }
        if self.source_unavailable {
            add_reason(out, CaptureReason::SourceUnavailable);
        }
        if self.permission_denied {
            add_reason(out, CaptureReason::PermissionDenied);
        }
        if self.collector_delayed {
            add_reason(out, CaptureReason::CollectorDelayed);
        }
        if self.backfill_limited {
            add_reason(out, CaptureReason::BackfillLimited);
        }
        if page_truncated {
            add_reason(out, CaptureReason::PageLimited);
        }
        if self.collection_limited {
            add_reason(out, CaptureReason::CollectionLimited);
        }
    }
}

struct NormalizedEvidence<'a> {
    rows: Vec<&'a Observation>,
    superseded: usize,
}

fn clean_optional(value: Option<&str>) -> Option<&str> {
    value.filter(|part| !part.is_empty())
}

fn clean_owned(value: Option<&str>) -> Option<String> {
    clean_optional(value).map(str::to_owned)
}

fn observation_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
}

fn normalize_observations(observations: &[Observation]) -> NormalizedEvidence<'_> {
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for row in observations {
        let key = (row.harness_id.as_str(), row.event_id.as_str());
        let replace = match latest.get(&key) {
            Some(current) => {
                row.revision > current.revision
                    || (row.revision == current.revision
                        && row.observed_at_unix_ns > current.observed_at_unix_ns)
            }
            None => true,
        };
        if replace {
            latest.insert(key, row);
        }
    }
    let mut rows: Vec<&Observation> = latest.into_values().collect();
    rows.sort_unstable_by_key(|row| observation_order(row));
    let superseded = observations.len().saturating_sub(rows.len());
    NormalizedEvidence { rows, superseded }
}

fn add_reason(out: &mut Vec<CaptureReason>, reason: CaptureReason) {
    if !out.contains(&reason) && out.len() < MAX_CAPTURE_REASONS {
        out.push(reason);
    }
}

fn add_evidence_reason(out: &mut Vec<CoverageReason>, reason: CoverageReason) {
    if !out.contains(&reason) {
        out.push(reason);
    }
}

fn merge_source_diagnostics(
    target: &mut CaptureSourceDiagnostics,
    other: &CaptureSourceDiagnostics,
) {
    target.collector_delayed |= other.collector_delayed;
    target.permission_denied |= other.permission_denied;
    for (&class, &diagnostic) in &other.classes {
        target.classes.insert(class, diagnostic);
    }
}

fn source_failure_flags(failures: &[ExtensionFailure], source_id: &ExtensionId) -> (bool, bool) {
    let mut read_failed = false;
    let mut limited = false;
    for failure in failures
        .iter()
        .filter(|failure| failure.extension_id == *source_id)
    {
        match failure.stage {
            ExtensionStage::Poll
            | ExtensionStage::AdmissionPoll
            | ExtensionStage::AdmissionRead
            | ExtensionStage::AdmissionCursor => read_failed = true,
            ExtensionStage::AdmissionValidation
            | ExtensionStage::AdmissionCommit
            | ExtensionStage::AdmissionAck => limited = true,
            _ => {}
        }
    }
    (read_failed, limited)
}

fn backfill_limited(snapshot: &Snapshot, source_id: &ExtensionId) -> bool {
    snapshot.backfill.get(source_id).is_some_and(|progress| {
        matches!(
            progress.state,
            BackfillState::Running
                | BackfillState::Paused
                | BackfillState::Cancelling
                | BackfillState::Cancelled
                | BackfillState::Failed
        )
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct DiagnosticImpact {
    source_unavailable: bool,
    collection_limited: bool,
}

/// Map only source-neutral closed diagnostic labels to capture limitations.
/// Agent outcome errors are never mapped here; a missing event is never
/// inferred from an absent diagnostic.
fn diagnostic_impact(kind: &ObservationKind) -> Option<DiagnosticImpact> {
    let ObservationKind::Diagnostic { code, .. } = kind else {
        return None;
    };
    if code == "source_root_unavailable" {
        return Some(DiagnosticImpact {
            source_unavailable: true,
            collection_limited: false,
        });
    }
    let collection_limited = matches!(
        code.as_str(),
        "possible_source_gap" | "root_gap" | "cursor_expired"
    ) || code.starts_with("unsupported_")
        || code.starts_with("malformed_")
        || code.starts_with("oversized_")
        || code.ends_with("_unrepresented")
        || code.ends_with("_unavailable")
        || code.ends_with("_unresolved")
        || code.ends_with("_unknown");
    collection_limited.then_some(DiagnosticImpact {
        source_unavailable: false,
        collection_limited: true,
    })
}

fn apply_diagnostic_flags(row: &Observation, flags: &mut ScopeFlags) {
    if let Some(impact) = diagnostic_impact(&row.kind) {
        flags.source_unavailable |= impact.source_unavailable;
        flags.collection_limited |= impact.collection_limited;
    }
}

fn diagnostic_applies_to_run(
    row: &Observation,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> bool {
    if row.harness_id != *source_id || diagnostic_impact(&row.kind).is_none() {
        return false;
    }
    match row.identity.scope {
        ObservationScope::Source => true,
        ObservationScope::Session => {
            if row.identity.session_id.as_deref() != Some(session_id) {
                return false;
            }
            if let Some(diagnostic_worker) = clean_optional(row.identity.worker_id.as_deref())
                && Some(diagnostic_worker) != worker_id
            {
                return false;
            }
            if let Some(diagnostic_turn) = clean_optional(row.identity.turn_id.as_deref())
                && Some(diagnostic_turn) != turn_id
            {
                return false;
            }
            true
        }
    }
}

fn row_matches_run(
    row: &Observation,
    source_id: &ExtensionId,
    session_id: &str,
    worker_id: Option<&str>,
    turn_id: Option<&str>,
) -> bool {
    row.harness_id == *source_id
        && row.identity.scope == ObservationScope::Session
        && row.identity.session_id.as_deref() == Some(session_id)
        && clean_optional(row.identity.worker_id.as_deref()) == worker_id
        && clean_optional(row.identity.turn_id.as_deref()) == turn_id
}

fn class_of_observation(kind: &ObservationKind) -> Option<CaptureClass> {
    match kind {
        ObservationKind::Message { role } if role == "user" => Some(CaptureClass::Prompts),
        ObservationKind::Tool { category, .. } if category == "shell" => {
            Some(CaptureClass::Commands)
        }
        ObservationKind::Check { .. } => Some(CaptureClass::Checks),
        ObservationKind::FileEdit(_) | ObservationKind::FileChange(_) => {
            Some(CaptureClass::ReportedEdits)
        }
        ObservationKind::WorkerSpawn(_)
        | ObservationKind::WorkerLaunch(_)
        | ObservationKind::Relationship { .. } => Some(CaptureClass::DelegatedWorkerLinks),
        // Revision-link evidence is not an admitted observation kind in this
        // base; its coverage is driven by explicit source diagnostics (ER-04
        // owns future recorded artifact-link observations).
        _ => None,
    }
}

fn count_classes<'a>(rows: impl Iterator<Item = &'a Observation>) -> BTreeMap<CaptureClass, u64> {
    let mut counts: BTreeMap<CaptureClass, u64> = CAPTURE_CLASSES
        .into_iter()
        .map(|class| (class, 0))
        .collect();
    for row in rows {
        if let Some(class) = class_of_observation(&row.kind) {
            let count = counts.entry(class).or_insert(0);
            *count = count.saturating_add(1);
        }
    }
    counts
}

fn class_percent(
    state: CaptureState,
    count: u64,
    explicit_expected: Option<u64>,
    flags: ScopeFlags,
    page_truncated: bool,
) -> Option<CapturePercent> {
    if !matches!(state, CaptureState::Captured | CaptureState::Partial) {
        return None;
    }
    let bounded = flags.any_limitation(page_truncated);
    let denominator = match explicit_expected {
        Some(expected) if expected > 0 => expected,
        _ if state == CaptureState::Captured && !bounded && count > 0 => count,
        _ => return None,
    };
    let value = ((u128::from(count) * 100) / u128::from(denominator)).min(100) as u8;
    let basis = if explicit_expected.is_some() {
        if bounded {
            CapturePercentBasis::LoadedPageBoundedScan
        } else {
            CapturePercentBasis::ReportedScopeTotal
        }
    } else {
        CapturePercentBasis::CompleteBoundedScan
    };
    Some(CapturePercent {
        value,
        numerator: count,
        denominator,
        basis,
    })
}

fn build_class_coverage(
    class: CaptureClass,
    count: u64,
    diagnostic: SourceClassDiagnostic,
    explicit_expected: Option<u64>,
    flags: ScopeFlags,
    page_truncated: bool,
) -> (CaptureClassCoverage, Option<CapturePercent>) {
    let mut reasons = Vec::new();
    let (state, observed, expected) = match diagnostic.availability {
        SourceClassAvailability::Unsupported => {
            add_reason(&mut reasons, CaptureReason::UnsupportedBySource);
            (
                CaptureState::Unsupported,
                SummaryValue::NotApplicable,
                SummaryValue::NotApplicable,
            )
        }
        _ if flags.source_read_failed || flags.source_unavailable || flags.permission_denied => {
            if flags.source_read_failed {
                add_reason(&mut reasons, CaptureReason::SourceReadFailed);
            }
            if flags.source_unavailable {
                add_reason(&mut reasons, CaptureReason::SourceUnavailable);
            }
            if flags.permission_denied {
                add_reason(&mut reasons, CaptureReason::PermissionDenied);
            }
            (
                CaptureState::Unavailable,
                SummaryValue::Unknown,
                SummaryValue::Unknown,
            )
        }
        SourceClassAvailability::MetadataOnly => {
            add_reason(&mut reasons, CaptureReason::MetadataOnly);
            flags.append_limitation_reasons(page_truncated, &mut reasons);
            let observed = if flags.any_limitation(page_truncated) {
                SummaryValue::Partial(count)
            } else {
                SummaryValue::Known(count)
            };
            let expected = explicit_expected.map_or(SummaryValue::Unknown, SummaryValue::Known);
            (CaptureState::MetadataOnly, observed, expected)
        }
        SourceClassAvailability::Unavailable => {
            add_reason(
                &mut reasons,
                if class == CaptureClass::RevisionLinks {
                    CaptureReason::RevisionLinkageUnavailable
                } else {
                    CaptureReason::SourceUnavailable
                },
            );
            flags.append_limitation_reasons(page_truncated, &mut reasons);
            (
                CaptureState::Unavailable,
                SummaryValue::Unknown,
                SummaryValue::Unknown,
            )
        }
        SourceClassAvailability::Supported => {
            let limited = flags.any_limitation(page_truncated);
            if !limited {
                if let Some(expected_total) = explicit_expected
                    && expected_total > count
                {
                    add_reason(&mut reasons, CaptureReason::Unknown);
                    (
                        CaptureState::Partial,
                        SummaryValue::Known(count),
                        SummaryValue::Known(expected_total),
                    )
                } else {
                    (
                        CaptureState::Captured,
                        SummaryValue::Known(count),
                        SummaryValue::Known(explicit_expected.unwrap_or(count)),
                    )
                }
            } else {
                flags.append_limitation_reasons(page_truncated, &mut reasons);
                let expected = explicit_expected.map_or(SummaryValue::Unknown, SummaryValue::Known);
                if count > 0 || explicit_expected.is_some_and(|value| value > 0) {
                    (
                        CaptureState::Partial,
                        SummaryValue::Partial(count),
                        expected,
                    )
                } else {
                    (CaptureState::Unknown, SummaryValue::Unknown, expected)
                }
            }
        }
        SourceClassAvailability::Unknown => {
            add_reason(&mut reasons, CaptureReason::Unknown);
            flags.append_limitation_reasons(page_truncated, &mut reasons);
            let expected = explicit_expected.map_or(SummaryValue::Unknown, SummaryValue::Known);
            if count > 0 {
                (
                    CaptureState::Partial,
                    if flags.any_limitation(page_truncated) {
                        SummaryValue::Partial(count)
                    } else {
                        SummaryValue::Known(count)
                    },
                    expected,
                )
            } else {
                (CaptureState::Unknown, SummaryValue::Unknown, expected)
            }
        }
    };
    let coverage = CaptureClassCoverage {
        class,
        state,
        observed,
        expected,
        reasons,
    };
    let percent = class_percent(state, count, explicit_expected, flags, page_truncated);
    (coverage, percent)
}

fn build_scope_coverage(
    scope: CaptureScope,
    counts: &BTreeMap<CaptureClass, u64>,
    classes: &BTreeMap<CaptureClass, SourceClassDiagnostic>,
    explicit_expected: bool,
    flags: ScopeFlags,
    page_truncated: bool,
    diagnostics: &CaptureDiagnostics,
) -> (
    CaptureCoverage,
    BTreeMap<CaptureClass, Option<CapturePercent>>,
) {
    let snapshot_id = scope.snapshot_id.unwrap_or_default();
    let collection_truncated = flags.collection_truncated();
    let mut class_coverages = Vec::with_capacity(CAPTURE_CLASSES.len());
    let mut percents = BTreeMap::new();
    for class in CAPTURE_CLASSES {
        let diagnostic = classes.get(&class).copied().unwrap_or_default();
        let explicit = explicit_expected.then_some(diagnostic.expected).flatten();
        let (coverage, percent) = build_class_coverage(
            class,
            counts.get(&class).copied().unwrap_or(0),
            diagnostic,
            explicit,
            flags,
            page_truncated,
        );
        class_coverages.push(coverage);
        percents.insert(class, percent);
    }
    let mut evidence_reasons = Vec::new();
    if page_truncated {
        add_evidence_reason(
            &mut evidence_reasons,
            CoverageReason::EarlierObservationsOmitted,
        );
    }
    if collection_truncated {
        add_evidence_reason(
            &mut evidence_reasons,
            CoverageReason::CollectionLimitReached,
        );
    }
    let evidence_state = if page_truncated || collection_truncated {
        CoverageState::Partial
    } else {
        CoverageState::Complete
    };
    let evidence = EvidenceCoverage {
        state: evidence_state,
        page_truncated,
        collection_truncated,
        retained_observations: diagnostics.retained_observations,
        receipt_sequence: diagnostics.receipt_sequence,
        snapshot_id: Some(snapshot_id),
        reasons: evidence_reasons,
    };
    let evidence_complete = !page_truncated && !collection_truncated;
    let all_captured = class_coverages
        .iter()
        .all(|class| class.state == CaptureState::Captured);
    let state = if evidence_complete && all_captured {
        CaptureState::Captured
    } else if class_coverages
        .iter()
        .all(|class| class.state == CaptureState::Unsupported)
    {
        CaptureState::Unsupported
    } else {
        let applicable: Vec<&CaptureClassCoverage> = class_coverages
            .iter()
            .filter(|class| class.state != CaptureState::Unsupported)
            .collect();
        if applicable.is_empty() {
            CaptureState::Unsupported
        } else if applicable
            .iter()
            .all(|class| class.state == CaptureState::MetadataOnly)
        {
            CaptureState::MetadataOnly
        } else if applicable
            .iter()
            .all(|class| class.state == CaptureState::Unavailable)
        {
            CaptureState::Unavailable
        } else if applicable
            .iter()
            .all(|class| class.state == CaptureState::Unknown)
        {
            CaptureState::Unknown
        } else {
            CaptureState::Partial
        }
    };
    let mut reasons = Vec::new();
    flags.append_limitation_reasons(page_truncated, &mut reasons);
    for class in &class_coverages {
        for reason in &class.reasons {
            add_reason(&mut reasons, *reason);
        }
    }
    let coverage = CaptureCoverage {
        scope,
        state,
        evidence,
        classes: class_coverages,
        classes_truncated: false,
        reasons,
    };
    (coverage, percents)
}

fn push_scope_metrics(
    metrics: &mut Vec<CaptureQualityMetric>,
    coverage: &CaptureCoverage,
    percents: &BTreeMap<CaptureClass, Option<CapturePercent>>,
) {
    let metric_coverage = CaptureMetricCoverage {
        scope_state: coverage.state,
        evidence_state: coverage.evidence.state,
        page_truncated: coverage.evidence.page_truncated,
        collection_truncated: coverage.evidence.collection_truncated,
        coverage_reasons: coverage.reasons.clone(),
    };
    for class in &coverage.classes {
        metrics.push(CaptureQualityMetric {
            scope: coverage.scope.clone(),
            class: class.class,
            state: class.state,
            observed: class.observed.clone(),
            expected: class.expected.clone(),
            reasons: class.reasons.clone(),
            coverage: metric_coverage.clone(),
            percent: percents.get(&class.class).cloned().flatten(),
        });
    }
}

struct SourceContext {
    source_id: ExtensionId,
    classes: BTreeMap<CaptureClass, SourceClassDiagnostic>,
    base_flags: ScopeFlags,
}

/// Project bounded per-source and per-run capture quality from one loaded page
/// and existing collector/source diagnostics.
pub(crate) fn project_capture_quality(
    snapshot: &Snapshot,
    diagnostics: &CaptureDiagnostics,
) -> CaptureQualityReport {
    let normalized = normalize_observations(&snapshot.observations);
    let mut configured: BTreeMap<ExtensionId, CaptureSourceDiagnostics> = BTreeMap::new();
    for source in &diagnostics.sources {
        match configured.get_mut(&source.source_id) {
            Some(existing) => merge_source_diagnostics(existing, source),
            None => {
                configured.insert(source.source_id.clone(), source.clone());
            }
        }
    }

    let mut source_ids: BTreeSet<ExtensionId> = configured.keys().cloned().collect();
    for row in &normalized.rows {
        source_ids.insert(row.harness_id.clone());
    }
    let sources_seen = source_ids.len();
    let sources_truncated = sources_seen > MAX_CAPTURE_SOURCES;
    let included_sources: Vec<ExtensionId> =
        source_ids.into_iter().take(MAX_CAPTURE_SOURCES).collect();
    let included_source_set: BTreeSet<&ExtensionId> = included_sources.iter().collect();

    let mut run_keys: BTreeSet<(ExtensionId, String, Option<String>, Option<String>)> =
        BTreeSet::new();
    for row in &normalized.rows {
        if !included_source_set.contains(&row.harness_id)
            || row.identity.scope != ObservationScope::Session
        {
            continue;
        }
        let Some(session_id) = clean_optional(row.identity.session_id.as_deref()) else {
            continue;
        };
        run_keys.insert((
            row.harness_id.clone(),
            session_id.to_owned(),
            clean_owned(row.identity.worker_id.as_deref()),
            clean_owned(row.identity.turn_id.as_deref()),
        ));
    }
    let run_scopes_seen = run_keys.len();
    let run_scopes_truncated = run_scopes_seen > MAX_CAPTURE_RUN_SCOPES;
    let included_runs: Vec<(ExtensionId, String, Option<String>, Option<String>)> =
        run_keys.into_iter().take(MAX_CAPTURE_RUN_SCOPES).collect();

    let discovery = diagnostics.discovery;
    let discovery_backfill_limited =
        discovery.is_some_and(|value| value.outside_window > 0 || value.outside_cap > 0);
    let discovery_collection_limited =
        discovery.is_some_and(|value| value.scan_partial || value.handles_partial);
    let projection_collection_limited =
        diagnostics.collection_truncated || sources_truncated || run_scopes_truncated;

    let page_truncated = snapshot.observations_truncated;
    let snapshot_id = snapshot.history_snapshot_id;
    let mut source_coverages = Vec::with_capacity(included_sources.len());
    let mut run_coverages = Vec::with_capacity(included_runs.len());
    let mut metrics = Vec::new();
    let mut contexts: BTreeMap<ExtensionId, SourceContext> = BTreeMap::new();

    for source_id in &included_sources {
        let source_diag = configured.get(source_id);
        let classes = source_diag
            .map(|diag| diag.classes.clone())
            .unwrap_or_default();
        let (read_failed, failure_limited) = source_failure_flags(&snapshot.failures, source_id);
        let base_flags = ScopeFlags {
            collector_delayed: source_diag.is_some_and(|diag| diag.collector_delayed),
            permission_denied: source_diag.is_some_and(|diag| diag.permission_denied),
            source_read_failed: read_failed,
            source_unavailable: false,
            backfill_limited: backfill_limited(snapshot, source_id) || discovery_backfill_limited,
            collection_limited: failure_limited
                || discovery_collection_limited
                || projection_collection_limited,
        };
        contexts.insert(
            source_id.clone(),
            SourceContext {
                source_id: source_id.clone(),
                classes,
                base_flags,
            },
        );
    }

    for source_id in &included_sources {
        let Some(context) = contexts.get(source_id) else {
            continue;
        };
        let rows: Vec<&Observation> = normalized
            .rows
            .iter()
            .copied()
            .filter(|row| row.harness_id == *source_id)
            .collect();
        let counts = count_classes(rows.iter().copied());
        let mut flags = context.base_flags;
        for row in &rows {
            apply_diagnostic_flags(row, &mut flags);
        }
        let scope = CaptureScope {
            source_id: context.source_id.clone(),
            session_id: None,
            worker_id: None,
            turn_id: None,
            snapshot_id: Some(snapshot_id),
        };
        let (coverage, percents) = build_scope_coverage(
            scope,
            &counts,
            &context.classes,
            true,
            flags,
            page_truncated,
            diagnostics,
        );
        push_scope_metrics(&mut metrics, &coverage, &percents);
        source_coverages.push(coverage);
    }

    for (source_id, session_id, worker_id, turn_id) in &included_runs {
        let Some(context) = contexts.get(source_id) else {
            continue;
        };
        let rows: Vec<&Observation> = normalized
            .rows
            .iter()
            .copied()
            .filter(|row| {
                row_matches_run(
                    row,
                    source_id,
                    session_id,
                    worker_id.as_deref(),
                    turn_id.as_deref(),
                )
            })
            .collect();
        let counts = count_classes(rows.iter().copied());
        let mut flags = context.base_flags;
        for row in &normalized.rows {
            if diagnostic_applies_to_run(
                row,
                source_id,
                session_id,
                worker_id.as_deref(),
                turn_id.as_deref(),
            ) {
                apply_diagnostic_flags(row, &mut flags);
            }
        }
        let scope = CaptureScope {
            source_id: source_id.clone(),
            session_id: Some(session_id.clone()),
            worker_id: worker_id.clone(),
            turn_id: turn_id.clone(),
            snapshot_id: Some(snapshot_id),
        };
        let (coverage, percents) = build_scope_coverage(
            scope,
            &counts,
            &context.classes,
            false,
            flags,
            page_truncated,
            diagnostics,
        );
        push_scope_metrics(&mut metrics, &coverage, &percents);
        run_coverages.push(coverage);
    }

    let bounds = CaptureQualityBounds {
        snapshot_id,
        observations_loaded: snapshot.observations.len(),
        observations_scanned: normalized.rows.len(),
        superseded_observations: normalized.superseded,
        page_truncated,
        collection_truncated: diagnostics.collection_truncated
            || sources_truncated
            || run_scopes_truncated
            || discovery_backfill_limited
            || discovery_collection_limited,
        sources_seen,
        sources_scanned: included_sources.len(),
        sources_truncated,
        run_scopes_seen,
        run_scopes_scanned: included_runs.len(),
        run_scopes_truncated,
        max_run_scopes: MAX_CAPTURE_RUN_SCOPES,
        discovery,
        retained_observations: diagnostics.retained_observations,
        receipt_sequence: diagnostics.receipt_sequence,
    };
    CaptureQualityReport {
        sources: source_coverages,
        runs: run_coverages,
        metrics,
        bounds,
    }
}

#[cfg(test)]
mod tests;
