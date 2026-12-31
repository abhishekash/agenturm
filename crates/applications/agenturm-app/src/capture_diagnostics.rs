//! Per-source capture diagnostics presenter.
//!
//! This module turns the bounded ER-03 capture-quality projection and the
//! ER-07 descriptor capability report into metadata-only diagnostics suitable
//! for a CLI report or a collection-diagnostics view. It never probes a source,
//! reads native content, starts collection, enables capture or changes a
//! content grant.
//!
//! Every rendered row keeps these states distinct:
//! - saved history on a bounded page;
//! - backfill cap / discovery window;
//! - source error or unavailable source;
//! - delayed collection;
//! - metadata-only evidence;
//! - permission denied;
//! - unsupported revision linkage;
//! - unsupported evidence classes and unknown coverage.
//!
//! Capability qualification comes from registered ER-07 descriptors only.
//! `synthetic-only` is never promoted to `live-qualified`, and no descriptor
//! implies live parity for a source or for the current worktree. No row makes
//! a global healthy or complete-history claim from one available source.

#![allow(dead_code)] // Public report is wired into shared CLI/workspace entrypoints by the orchestrator.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use agenturm_kernel::evidence_contracts::{
    CaptureClass, CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
};
use agenturm_kernel::work_summary::{CoverageState, SummaryValue};
use agenturm_kernel::{ExtensionId, ObservationQuery, ReadSnapshot, Snapshot};
use agenturm_protocol::capability_report::{
    CONTEXT_DIMENSIONS, CapabilityDimension, CapabilityLimitation, CapabilityReport,
    CapabilitySummary, EVIDENCE_DIMENSIONS, ProviderOrigin, QualificationProvenance,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::discovery::DiscoveryCoverage;
use crate::session_evidence::capture_quality::{
    CaptureDiagnostics, CapturePercent, CapturePercentBasis, CaptureQualityReport,
    project_capture_quality,
};
use agenturm_store::Store;

pub const CAPTURE_DIAGNOSTICS_SCHEMA_VERSION: u16 = 1;
pub const DEFAULT_CAPTURE_DIAGNOSTICS_LIMIT: usize = 2048;
pub const MAX_CAPTURE_DIAGNOSTICS_LIMIT: usize = 16_384;

/// Opt-in CLI options for the bounded, metadata-only capture diagnostics view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureDiagnosticsOptions {
    pub db: PathBuf,
    pub json: bool,
    pub limit: usize,
}

/// Read one bounded saved-history page and render capture-quality diagnostics.
///
/// This is an explicit operator-invoked, read-only report: it opens the store
/// read-only, performs no collection, grants no content access, and never
/// claims complete history or live provider parity. Source-to-provider links
/// are intentionally absent unless supplied by a caller that owns that exact
/// mapping; bundled capability descriptors are still summarized.
pub fn execute_capture_diagnostics(options: &CaptureDiagnosticsOptions) -> Result<String, String> {
    if options.limit == 0 || options.limit > MAX_CAPTURE_DIAGNOSTICS_LIMIT {
        return Err(format!(
            "--limit must be between 1 and {MAX_CAPTURE_DIAGNOSTICS_LIMIT}"
        ));
    }
    let store = Store::open_read_only(&options.db)
        .map_err(|error| format!("open existing store failed: {error}"))?;
    let page = store
        .query_observations(&ObservationQuery::latest(options.limit))
        .map_err(|error| format!("read observations failed: {error}"))?;
    let snapshot = Snapshot {
        observations: page.observations,
        observations_truncated: page.has_more,
        history_snapshot_id: page.snapshot_id,
        ..Snapshot::default()
    };
    let capability = crate::capability_report::bundled_report()
        .map_err(|error| format!("capability descriptors unavailable: {error}"))?;
    let report = capture_diagnostics(
        &snapshot,
        &CaptureDiagnostics::default(),
        Some(&capability),
        &BTreeMap::new(),
    );
    if options.json {
        report.to_json_pretty()
    } else {
        Ok(report.render_text())
    }
}

const SCOPE_NOTE: &str = "Per-source saved-history diagnostics only; no global health or complete-history claim, no live-parity claim, and no capture or content-grant change.";
const CAPABILITY_NOTE: &str = "Qualification provenance comes from registered provider descriptors only; synthetic-only is not live-qualified and no descriptor implies live parity for a source or current capture.";

/// One decision-relevant diagnostics condition with exactly one safe next
/// action. None of the actions enables capture or creates/widens a grant.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticsConditionKind {
    SavedHistory,
    BackfillCap,
    SourceError,
    DelayedCollection,
    MetadataOnly,
    PermissionDenied,
    UnsupportedRevisionLinkage,
    UnsupportedClass,
    CollectionLimited,
    UnknownCoverage,
}

impl DiagnosticsConditionKind {
    pub const ALL: [Self; 10] = [
        Self::SavedHistory,
        Self::BackfillCap,
        Self::SourceError,
        Self::DelayedCollection,
        Self::MetadataOnly,
        Self::PermissionDenied,
        Self::UnsupportedRevisionLinkage,
        Self::UnsupportedClass,
        Self::CollectionLimited,
        Self::UnknownCoverage,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SavedHistory => "Saved history (bounded page)",
            Self::BackfillCap => "Backfill cap",
            Self::SourceError => "Source error",
            Self::DelayedCollection => "Delayed collection",
            Self::MetadataOnly => "Metadata-only evidence",
            Self::PermissionDenied => "Permission denied",
            Self::UnsupportedRevisionLinkage => "Unsupported revision linkage",
            Self::UnsupportedClass => "Unsupported evidence class",
            Self::CollectionLimited => "Collection limited",
            Self::UnknownCoverage => "Unknown coverage",
        }
    }

    /// The single safe next action for this condition. Actions are operator
    /// guidance text only: they never start collection by themselves, enable
    /// capture, or create/widen a content grant.
    pub const fn safe_next_action(self) -> &'static str {
        match self {
            Self::SavedHistory => {
                "Open saved history for this source; do not infer earlier uncaptured events."
            }
            Self::BackfillCap => {
                "Read retained saved history; backfill covers only the recent window and session cap and does not widen."
            }
            Self::SourceError => {
                "Check this source with `agenturm doctor`; saved history remains readable."
            }
            Self::DelayedCollection => {
                "Run explicit collection from existing collection controls, then reopen diagnostics; the saved snapshot stays unchanged."
            }
            Self::MetadataOnly => {
                "Check the owning agent or configured exporter for raw output; metadata is retained without raw content."
            }
            Self::PermissionDenied => {
                "Open recorded failure metadata; request access through existing content grant controls (no grant is created here)."
            }
            Self::UnsupportedRevisionLinkage => {
                "Use chronological review evidence; no exact revision link can be claimed for this source."
            }
            Self::UnsupportedClass => {
                "Use the supported evidence classes; unsupported is not zero or missing."
            }
            Self::CollectionLimited => {
                "Open saved history for this source; bounded collection does not prove an event was absent."
            }
            Self::UnknownCoverage => {
                "Inspect source collection status; unknown coverage is not zero or missing."
            }
        }
    }

    fn from_reason(reason: CaptureReason) -> Self {
        match reason {
            CaptureReason::MetadataOnly => Self::MetadataOnly,
            CaptureReason::UnsupportedBySource => Self::UnsupportedClass,
            CaptureReason::SourceUnavailable | CaptureReason::SourceReadFailed => Self::SourceError,
            CaptureReason::PermissionDenied => Self::PermissionDenied,
            CaptureReason::CollectorDelayed => Self::DelayedCollection,
            CaptureReason::BackfillLimited => Self::BackfillCap,
            CaptureReason::PageLimited => Self::SavedHistory,
            CaptureReason::CollectionLimited => Self::CollectionLimited,
            CaptureReason::RevisionLinkageUnavailable => Self::UnsupportedRevisionLinkage,
            CaptureReason::Unknown => Self::UnknownCoverage,
        }
    }
}

/// The denominator basis shown with a bounded percentage.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenominatorBasis {
    LoadedPageBoundedScan,
    ReportedScopeTotal,
    CompleteBoundedScan,
}

impl DenominatorBasis {
    pub const fn label(self) -> &'static str {
        match self {
            Self::LoadedPageBoundedScan => "loaded page (bounded scan)",
            Self::ReportedScopeTotal => "reported total for scope",
            Self::CompleteBoundedScan => "complete bounded scan (not global history)",
        }
    }
}

impl From<CapturePercentBasis> for DenominatorBasis {
    fn from(basis: CapturePercentBasis) -> Self {
        match basis {
            CapturePercentBasis::LoadedPageBoundedScan => Self::LoadedPageBoundedScan,
            CapturePercentBasis::ReportedScopeTotal => Self::ReportedScopeTotal,
            CapturePercentBasis::CompleteBoundedScan => Self::CompleteBoundedScan,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapturePercentDiagnostics {
    pub value: u8,
    pub numerator: u64,
    pub denominator: u64,
    pub basis: DenominatorBasis,
    pub label: String,
}

impl From<&CapturePercent> for CapturePercentDiagnostics {
    fn from(percent: &CapturePercent) -> Self {
        Self {
            value: percent.value,
            numerator: percent.numerator,
            denominator: percent.denominator,
            basis: DenominatorBasis::from(percent.basis),
            label: percent.label(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessBasis {
    SavedHistory,
}

/// Explicit per-scope freshness from the bounded ER-03 projection. It never
/// uses wall-clock time to infer that saved history is current or complete.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFreshness {
    pub basis: FreshnessBasis,
    pub snapshot_id: Option<ReadSnapshot>,
    pub page_truncated: bool,
    pub collection_truncated: bool,
    pub collection_delayed: bool,
    pub backfill_limited: bool,
    pub source_error: bool,
    pub retained_observations: Option<u64>,
    pub receipt_sequence: Option<u64>,
}

impl SourceFreshness {
    pub fn label(&self) -> String {
        let mut parts = vec![
            "saved history".to_owned(),
            match self.snapshot_id {
                Some(snapshot) => format!("snapshot {snapshot}"),
                None => "snapshot unknown".to_owned(),
            },
        ];
        if self.source_error {
            parts.push("source error".into());
        }
        if self.collection_delayed {
            parts.push("collector delayed".into());
        }
        if self.backfill_limited {
            parts.push("backfill cap applied".into());
        }
        if self.page_truncated {
            parts.push("page-bounded (earlier observations omitted)".into());
        }
        if self.collection_truncated
            && !(self.source_error || self.collection_delayed || self.backfill_limited)
        {
            parts.push("collection limited".into());
        }
        if !self.page_truncated && !self.collection_truncated {
            parts.push("loaded page complete for this bounded scope only".into());
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureClassDiagnostics {
    pub class: CaptureClass,
    pub state: CaptureState,
    pub observed: SummaryValue<u64>,
    pub expected: SummaryValue<u64>,
    pub reasons: Vec<CaptureReason>,
    pub percent: Option<CapturePercentDiagnostics>,
    pub note: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsCondition {
    pub kind: DiagnosticsConditionKind,
    pub detail: String,
    pub affected_classes: Vec<CaptureClass>,
    pub next_action: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityDimensionDiagnostics {
    pub dimension: CapabilityDimension,
    pub provenance: QualificationProvenance,
    pub limitations: Vec<CapabilityLimitation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCapabilityLink {
    pub plugin_id: String,
    pub display_name: String,
    pub origin: ProviderOrigin,
    pub dimensions: Vec<CapabilityDimensionDiagnostics>,
    pub live_qualified_cells: usize,
    pub synthetic_only_cells: usize,
    pub unsupported_cells: usize,
    pub unknown_cells: usize,
    pub revision_evidence: QualificationProvenance,
}

impl SourceCapabilityLink {
    fn from_provider(provider: &ProviderCapabilityDiagnostics) -> Self {
        let mut live_qualified_cells = 0usize;
        let mut synthetic_only_cells = 0usize;
        let mut unsupported_cells = 0usize;
        let mut unknown_cells = 0usize;
        for dimension in &provider.dimensions {
            match dimension.provenance {
                QualificationProvenance::LiveQualified => live_qualified_cells += 1,
                QualificationProvenance::SyntheticOnly => synthetic_only_cells += 1,
                QualificationProvenance::Unsupported => unsupported_cells += 1,
                QualificationProvenance::Unknown => unknown_cells += 1,
            }
        }
        let revision_evidence = provider
            .dimension(CapabilityDimension::RevisionEvidence)
            .map_or(QualificationProvenance::Unknown, |dimension| {
                dimension.provenance
            });
        Self {
            plugin_id: provider.plugin_id.clone(),
            display_name: provider.display_name.clone(),
            origin: provider.origin,
            dimensions: provider.dimensions.clone(),
            live_qualified_cells,
            synthetic_only_cells,
            unsupported_cells,
            unknown_cells,
            revision_evidence,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilityDiagnostics {
    pub plugin_id: String,
    pub display_name: String,
    pub origin: ProviderOrigin,
    pub dimensions: Vec<CapabilityDimensionDiagnostics>,
}

impl ProviderCapabilityDiagnostics {
    pub fn dimension(
        &self,
        dimension: CapabilityDimension,
    ) -> Option<&CapabilityDimensionDiagnostics> {
        self.dimensions
            .iter()
            .find(|entry| entry.dimension == dimension)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySummaryDiagnostics {
    pub providers: usize,
    pub cells: usize,
    pub live_qualified: usize,
    pub synthetic_only: usize,
    pub unsupported: usize,
    pub unknown: usize,
}

impl From<&CapabilitySummary> for CapabilitySummaryDiagnostics {
    fn from(summary: &CapabilitySummary) -> Self {
        Self {
            providers: summary.providers,
            cells: summary.cells,
            live_qualified: summary.live_qualified,
            synthetic_only: summary.synthetic_only,
            unsupported: summary.unsupported,
            unknown: summary.unknown,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityQualificationDiagnostics {
    pub schema_version: u16,
    pub metadata_only: bool,
    pub summary: CapabilitySummaryDiagnostics,
    pub providers: Vec<ProviderCapabilityDiagnostics>,
    pub note: String,
}

impl CapabilityQualificationDiagnostics {
    fn from_report(report: &CapabilityReport) -> Self {
        let providers = report
            .providers
            .iter()
            .map(|provider| ProviderCapabilityDiagnostics {
                plugin_id: provider.plugin_id.clone(),
                display_name: provider.display_name.clone(),
                origin: provider.origin,
                dimensions: provider
                    .dimensions
                    .iter()
                    .map(|assessment| CapabilityDimensionDiagnostics {
                        dimension: assessment.dimension,
                        provenance: assessment.provenance,
                        limitations: assessment.limitations.clone(),
                    })
                    .collect(),
            })
            .collect();
        Self {
            schema_version: report.schema_version,
            metadata_only: report.metadata_only,
            summary: CapabilitySummaryDiagnostics::from(&report.summary),
            providers,
            note: CAPABILITY_NOTE.to_owned(),
        }
    }

    pub fn provider(&self, plugin_id: &str) -> Option<&ProviderCapabilityDiagnostics> {
        self.providers
            .iter()
            .find(|provider| provider.plugin_id == plugin_id)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryDiagnosticsBounds {
    pub selected: usize,
    pub eligible: usize,
    pub open_selected: usize,
    pub open_found: usize,
    pub excluded_reviews: usize,
    pub outside_window: usize,
    pub outside_cap: usize,
    pub selected_reviews: usize,
    pub scan_partial: bool,
    pub handles_partial: bool,
}

impl From<DiscoveryCoverage> for DiscoveryDiagnosticsBounds {
    fn from(discovery: DiscoveryCoverage) -> Self {
        Self {
            selected: discovery.selected,
            eligible: discovery.eligible,
            open_selected: discovery.open_selected,
            open_found: discovery.open_found,
            excluded_reviews: discovery.excluded_reviews,
            outside_window: discovery.outside_window,
            outside_cap: discovery.outside_cap,
            selected_reviews: discovery.selected_reviews,
            scan_partial: discovery.scan_partial,
            handles_partial: discovery.handles_partial,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureDiagnosticsBounds {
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
    pub discovery: Option<DiscoveryDiagnosticsBounds>,
    pub retained_observations: Option<u64>,
    pub receipt_sequence: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureScopeDiagnostics {
    pub scope: CaptureScope,
    pub freshness: SourceFreshness,
    pub state: CaptureState,
    pub evidence_state: CoverageState,
    pub reasons: Vec<CaptureReason>,
    pub classes: Vec<CaptureClassDiagnostics>,
    pub conditions: Vec<DiagnosticsCondition>,
    pub capability_link: Option<SourceCapabilityLink>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsSideEffects {
    pub capture_enabled: bool,
    pub collection_started: bool,
    pub content_grant_created_or_widened: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionCount {
    pub kind: DiagnosticsConditionKind,
    pub sources: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsSummary {
    pub sources_seen: usize,
    pub sources_reported: usize,
    pub sources_with_conditions: usize,
    pub runs_seen: usize,
    pub runs_reported: usize,
    pub condition_counts: Vec<ConditionCount>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureDiagnosticsReport {
    pub schema_version: u16,
    pub metadata_only: bool,
    pub global_history_complete: bool,
    pub live_parity_claimed: bool,
    pub side_effects: DiagnosticsSideEffects,
    pub scope_note: String,
    pub bounds: CaptureDiagnosticsBounds,
    pub summary: DiagnosticsSummary,
    pub sources: Vec<CaptureScopeDiagnostics>,
    pub runs: Vec<CaptureScopeDiagnostics>,
    pub capability: Option<CapabilityQualificationDiagnostics>,
}

/// Project bounded capture quality and render the per-source diagnostics
/// report. This reads only the supplied snapshot and explicit diagnostics; it
/// never probes a source or mutates capture/grant state.
pub(crate) fn capture_diagnostics(
    snapshot: &Snapshot,
    diagnostics: &CaptureDiagnostics,
    capability: Option<&CapabilityReport>,
    source_providers: &BTreeMap<ExtensionId, String>,
) -> CaptureDiagnosticsReport {
    let quality = project_capture_quality(snapshot, diagnostics);
    present_capture_diagnostics(&quality, capability, source_providers)
}

/// Present an already-projected ER-03 report. Only an explicit
/// `source -> plugin_id` mapping links a source to an ER-07 descriptor; no
/// provider name is inferred from a source ID.
pub(crate) fn present_capture_diagnostics(
    quality: &CaptureQualityReport,
    capability: Option<&CapabilityReport>,
    source_providers: &BTreeMap<ExtensionId, String>,
) -> CaptureDiagnosticsReport {
    let capability_diagnostics = capability.map(CapabilityQualificationDiagnostics::from_report);
    let discovery = quality
        .bounds
        .discovery
        .map(DiscoveryDiagnosticsBounds::from);
    let bounds = CaptureDiagnosticsBounds {
        snapshot_id: quality.bounds.snapshot_id,
        observations_loaded: quality.bounds.observations_loaded,
        observations_scanned: quality.bounds.observations_scanned,
        superseded_observations: quality.bounds.superseded_observations,
        page_truncated: quality.bounds.page_truncated,
        collection_truncated: quality.bounds.collection_truncated,
        sources_seen: quality.bounds.sources_seen,
        sources_scanned: quality.bounds.sources_scanned,
        sources_truncated: quality.bounds.sources_truncated,
        run_scopes_seen: quality.bounds.run_scopes_seen,
        run_scopes_scanned: quality.bounds.run_scopes_scanned,
        run_scopes_truncated: quality.bounds.run_scopes_truncated,
        max_run_scopes: quality.bounds.max_run_scopes,
        discovery,
        retained_observations: quality.bounds.retained_observations,
        receipt_sequence: quality.bounds.receipt_sequence,
    };
    let build = |coverage: &CaptureCoverage| {
        build_scope_diagnostics(
            quality,
            coverage,
            &bounds.discovery,
            capability_diagnostics.as_ref(),
            source_providers,
        )
    };
    let sources: Vec<CaptureScopeDiagnostics> = quality.sources.iter().map(build).collect();
    let runs: Vec<CaptureScopeDiagnostics> = quality.runs.iter().map(build).collect();
    let mut condition_sources: BTreeMap<DiagnosticsConditionKind, usize> = BTreeMap::new();
    for source in &sources {
        for condition in &source.conditions {
            *condition_sources.entry(condition.kind).or_default() += 1;
        }
    }
    let condition_counts = condition_sources
        .into_iter()
        .map(|(kind, sources)| ConditionCount { kind, sources })
        .collect();
    let summary = DiagnosticsSummary {
        sources_seen: quality.bounds.sources_seen,
        sources_reported: sources.len(),
        sources_with_conditions: sources
            .iter()
            .filter(|source| !source.conditions.is_empty())
            .count(),
        runs_seen: quality.bounds.run_scopes_seen,
        runs_reported: runs.len(),
        condition_counts,
    };
    CaptureDiagnosticsReport {
        schema_version: CAPTURE_DIAGNOSTICS_SCHEMA_VERSION,
        metadata_only: true,
        global_history_complete: false,
        live_parity_claimed: false,
        side_effects: DiagnosticsSideEffects {
            capture_enabled: false,
            collection_started: false,
            content_grant_created_or_widened: false,
        },
        scope_note: SCOPE_NOTE.to_owned(),
        bounds,
        summary,
        sources,
        runs,
        capability: capability_diagnostics,
    }
}

fn build_scope_diagnostics(
    quality: &CaptureQualityReport,
    coverage: &CaptureCoverage,
    discovery: &Option<DiscoveryDiagnosticsBounds>,
    capability: Option<&CapabilityQualificationDiagnostics>,
    source_providers: &BTreeMap<ExtensionId, String>,
) -> CaptureScopeDiagnostics {
    let classes = coverage
        .classes
        .iter()
        .map(|class| {
            let percent = quality
                .metric(&coverage.scope, class.class)
                .and_then(|metric| metric.percent.as_ref())
                .map(CapturePercentDiagnostics::from);
            CaptureClassDiagnostics {
                class: class.class,
                state: class.state,
                observed: class.observed.clone(),
                expected: class.expected.clone(),
                reasons: class.reasons.clone(),
                percent,
                note: class_note(class.state),
            }
        })
        .collect();
    let freshness = SourceFreshness {
        basis: FreshnessBasis::SavedHistory,
        snapshot_id: coverage.scope.snapshot_id.or(coverage.evidence.snapshot_id),
        page_truncated: coverage.evidence.page_truncated,
        collection_truncated: coverage.evidence.collection_truncated,
        collection_delayed: coverage_has_reason(coverage, CaptureReason::CollectorDelayed),
        backfill_limited: coverage_has_reason(coverage, CaptureReason::BackfillLimited),
        source_error: coverage_has_reason(coverage, CaptureReason::SourceReadFailed)
            || coverage_has_reason(coverage, CaptureReason::SourceUnavailable),
        retained_observations: coverage.evidence.retained_observations,
        receipt_sequence: coverage.evidence.receipt_sequence,
    };
    let conditions = build_conditions(coverage, discovery);
    let capability_link = capability.and_then(|report| {
        let plugin_id = source_providers.get(&coverage.scope.source_id)?;
        report
            .provider(plugin_id)
            .map(SourceCapabilityLink::from_provider)
    });
    CaptureScopeDiagnostics {
        scope: coverage.scope.clone(),
        freshness,
        state: coverage.state,
        evidence_state: coverage.evidence.state,
        reasons: coverage.reasons.clone(),
        classes,
        conditions,
        capability_link,
    }
}

fn coverage_has_reason(coverage: &CaptureCoverage, reason: CaptureReason) -> bool {
    coverage.reasons.contains(&reason)
        || coverage
            .classes
            .iter()
            .any(|class| class.reasons.contains(&reason))
}

fn build_conditions(
    coverage: &CaptureCoverage,
    discovery: &Option<DiscoveryDiagnosticsBounds>,
) -> Vec<DiagnosticsCondition> {
    let mut affected: BTreeMap<DiagnosticsConditionKind, BTreeSet<CaptureClass>> = BTreeMap::new();
    for class in &coverage.classes {
        let mut class_has_reason = false;
        for reason in &class.reasons {
            class_has_reason = true;
            affected
                .entry(DiagnosticsConditionKind::from_reason(*reason))
                .or_default()
                .insert(class.class);
        }
        if class_has_reason {
            continue;
        }
        let state_kind = match class.state {
            CaptureState::Unsupported => Some(DiagnosticsConditionKind::UnsupportedClass),
            CaptureState::MetadataOnly => Some(DiagnosticsConditionKind::MetadataOnly),
            CaptureState::Unknown => Some(DiagnosticsConditionKind::UnknownCoverage),
            _ => None,
        };
        if let Some(kind) = state_kind {
            affected.entry(kind).or_default().insert(class.class);
        }
    }
    for reason in &coverage.reasons {
        affected
            .entry(DiagnosticsConditionKind::from_reason(*reason))
            .or_default();
    }
    if coverage.evidence.page_truncated {
        affected
            .entry(DiagnosticsConditionKind::SavedHistory)
            .or_default();
    }
    let collection_specific = [
        DiagnosticsConditionKind::SourceError,
        DiagnosticsConditionKind::DelayedCollection,
        DiagnosticsConditionKind::BackfillCap,
        DiagnosticsConditionKind::PermissionDenied,
    ]
    .iter()
    .any(|kind| affected.contains_key(kind));
    if coverage.evidence.collection_truncated && !collection_specific {
        affected
            .entry(DiagnosticsConditionKind::CollectionLimited)
            .or_default();
    }
    if affected.is_empty() && coverage.state != CaptureState::Captured {
        affected
            .entry(DiagnosticsConditionKind::UnknownCoverage)
            .or_default();
    }
    affected
        .into_iter()
        .map(|(kind, classes)| DiagnosticsCondition {
            kind,
            detail: condition_detail(kind, coverage, discovery),
            affected_classes: classes.into_iter().collect(),
            next_action: kind.safe_next_action().to_owned(),
        })
        .collect()
}

fn condition_detail(
    kind: DiagnosticsConditionKind,
    coverage: &CaptureCoverage,
    discovery: &Option<DiscoveryDiagnosticsBounds>,
) -> String {
    match kind {
        DiagnosticsConditionKind::SavedHistory => {
            let mut parts = vec!["bounded saved page".to_owned()];
            if let Some(retained) = coverage.evidence.retained_observations {
                parts.push(format!("retained observations {retained}"));
            }
            if coverage.evidence.page_truncated {
                parts.push("earlier observations omitted".into());
            }
            parts.join(" · ")
        }
        DiagnosticsConditionKind::BackfillCap => match discovery {
            Some(discovery) if discovery.outside_window > 0 || discovery.outside_cap > 0 => {
                format!(
                    "backfill cap applied · {} outside 48h window · {} outside session cap",
                    discovery.outside_window, discovery.outside_cap
                )
            }
            Some(_) => "backfill cap applied · discovery scan bounded".into(),
            None => "backfill cap applied to the recent window and session limit".into(),
        },
        DiagnosticsConditionKind::SourceError => {
            if coverage_has_reason(coverage, CaptureReason::SourceReadFailed) {
                "source read failed · saved history remains readable".into()
            } else {
                "source unavailable · saved history remains readable".into()
            }
        }
        DiagnosticsConditionKind::DelayedCollection => {
            "collector delayed · later collection results are not in this saved snapshot".into()
        }
        DiagnosticsConditionKind::MetadataOnly => {
            "metadata-only evidence · raw output not captured".into()
        }
        DiagnosticsConditionKind::PermissionDenied => {
            "permission denied · access limitation, not missing evidence".into()
        }
        DiagnosticsConditionKind::UnsupportedRevisionLinkage => {
            "revision linkage unavailable · no exact revision evidence established".into()
        }
        DiagnosticsConditionKind::UnsupportedClass => {
            "unsupported by source · not zero and not missing".into()
        }
        DiagnosticsConditionKind::CollectionLimited => {
            "collection limited · loaded snapshot is bounded".into()
        }
        DiagnosticsConditionKind::UnknownCoverage => {
            "coverage unknown · absence on this page does not show an event never occurred".into()
        }
    }
}

fn class_note(state: CaptureState) -> String {
    match state {
        CaptureState::Captured => {
            "captured on the loaded page only; bounded scope does not claim global history".into()
        }
        CaptureState::Partial => {
            "partial bounded coverage; unrecorded events are not inferred".into()
        }
        CaptureState::MetadataOnly => "metadata-only evidence; raw content is not captured".into(),
        CaptureState::Unsupported => "unsupported by source; not zero and not missing".into(),
        CaptureState::Unavailable => {
            "unavailable in this scope; retained metadata does not establish absence".into()
        }
        CaptureState::Unknown => {
            "unknown coverage; absence on this page does not show an event never occurred".into()
        }
    }
}

fn capture_class_label(class: CaptureClass) -> &'static str {
    match class {
        CaptureClass::Prompts => "Prompts",
        CaptureClass::Commands => "Commands",
        CaptureClass::Checks => "Checks",
        CaptureClass::ReportedEdits => "Reported edits",
        CaptureClass::DelegatedWorkerLinks => "Delegated worker links",
        CaptureClass::RevisionLinks => "Revision links",
    }
}

fn capture_state_label(state: CaptureState) -> &'static str {
    match state {
        CaptureState::Captured => "captured",
        CaptureState::Partial => "partial",
        CaptureState::MetadataOnly => "metadata-only",
        CaptureState::Unsupported => "unsupported",
        CaptureState::Unavailable => "unavailable",
        CaptureState::Unknown => "unknown",
    }
}

fn coverage_state_label(state: CoverageState) -> &'static str {
    match state {
        CoverageState::Complete => "complete",
        CoverageState::Partial => "partial",
        CoverageState::Unknown => "unknown",
        CoverageState::Withheld => "withheld",
        CoverageState::NotApplicable => "not applicable",
    }
}

fn count_label(value: &SummaryValue<u64>) -> String {
    match value {
        SummaryValue::Known(value) => value.to_string(),
        SummaryValue::Partial(value) => format!("at least {value} (partial)"),
        SummaryValue::Unknown => "unknown".into(),
        SummaryValue::Absent => "absent".into(),
        SummaryValue::Withheld => "withheld".into(),
        SummaryValue::NotApplicable => "not applicable".into(),
    }
}

fn bool_label(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn origin_label(origin: ProviderOrigin) -> &'static str {
    match origin {
        ProviderOrigin::Bundled => "bundled",
        ProviderOrigin::Configured => "configured",
    }
}

fn percent_text(percent: &Option<CapturePercentDiagnostics>) -> String {
    match percent {
        Some(percent) => format!(
            "{} ({}/{})",
            percent.label, percent.numerator, percent.denominator
        ),
        None => "no bounded percent (denominator or applicable state unavailable)".into(),
    }
}

fn scope_title(scope: &CaptureScope, prefix: &str) -> String {
    let mut title = format!("{prefix} {}", scope.source_id.as_str());
    if let Some(session) = scope
        .session_id
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        let _ = write!(title, " · session {session}");
    }
    if let Some(worker) = scope.worker_id.as_deref().filter(|value| !value.is_empty()) {
        let _ = write!(title, " · worker {worker}");
    }
    if let Some(turn) = scope.turn_id.as_deref().filter(|value| !value.is_empty()) {
        let _ = write!(title, " · turn {turn}");
    }
    title
}

fn link_label(link: &SourceCapabilityLink) -> String {
    format!(
        "linked provider {} ({}, {}) · live-qualified {} · synthetic-only {} · unsupported {} · unknown {} · revision evidence {} · descriptor provenance only; no live parity implied",
        link.display_name,
        link.plugin_id,
        origin_label(link.origin),
        link.live_qualified_cells,
        link.synthetic_only_cells,
        link.unsupported_cells,
        link.unknown_cells,
        link.revision_evidence.label()
    )
}

impl CaptureDiagnosticsBounds {
    fn render_line(&self) -> String {
        let mut line = format!(
            "Bounds: snapshot {} · observations {} loaded / {} scanned · {} superseded · page truncated: {} · collection truncated: {} · sources {}/{} (truncated: {}) · runs {}/{} (max {} · truncated: {})",
            self.snapshot_id,
            self.observations_loaded,
            self.observations_scanned,
            self.superseded_observations,
            bool_label(self.page_truncated),
            bool_label(self.collection_truncated),
            self.sources_scanned,
            self.sources_seen,
            bool_label(self.sources_truncated),
            self.run_scopes_scanned,
            self.run_scopes_seen,
            self.max_run_scopes,
            bool_label(self.run_scopes_truncated)
        );
        match self.retained_observations {
            Some(retained) => {
                let _ = write!(line, " · retained observations {retained}");
            }
            None => line.push_str(" · retained observations unknown"),
        }
        match self.receipt_sequence {
            Some(sequence) => {
                let _ = write!(line, " · receipt sequence {sequence}");
            }
            None => line.push_str(" · receipt sequence unknown"),
        }
        line
    }
}

impl DiscoveryDiagnosticsBounds {
    fn render_line(&self) -> String {
        format!(
            "Discovery: {}/{} selected · {}/{} open handles · {} outside 48h window · {} outside session cap · {} internal reviews captured separately · scan partial: {} · handles partial: {}",
            self.selected,
            self.eligible,
            self.open_selected,
            self.open_found,
            self.outside_window,
            self.outside_cap,
            self.selected_reviews,
            bool_label(self.scan_partial),
            bool_label(self.handles_partial)
        )
    }
}

impl CaptureDiagnosticsReport {
    /// Deterministic plain-text report lines. Every line is bounded metadata:
    /// no prompt, command, path, payload or failure message text is included.
    pub fn render_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Agenturm capture diagnostics (schema {} · metadata only)",
                self.schema_version
            ),
            format!("Scope: {}", self.scope_note),
            format!(
                "Safety: global history complete: {} · live parity claimed: {} · capture enabled: {} · collection started: {} · content grants changed: {}",
                bool_label(self.global_history_complete),
                bool_label(self.live_parity_claimed),
                bool_label(self.side_effects.capture_enabled),
                bool_label(self.side_effects.collection_started),
                bool_label(self.side_effects.content_grant_created_or_widened)
            ),
            self.bounds.render_line(),
        ];
        if let Some(discovery) = &self.bounds.discovery {
            lines.push(discovery.render_line());
        }
        let conditions = if self.summary.condition_counts.is_empty() {
            "none recorded".to_owned()
        } else {
            self.summary
                .condition_counts
                .iter()
                .map(|count| format!("{} {}", count.kind.label(), count.sources))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        lines.push(format!(
            "Summary: sources reported {}/{} · sources with conditions {} · runs reported {}/{} · conditions: {}",
            self.summary.sources_reported,
            self.summary.sources_seen,
            self.summary.sources_with_conditions,
            self.summary.runs_reported,
            self.summary.runs_seen,
            conditions
        ));
        if self.sources.is_empty() {
            lines.push("Sources: none reported in the bounded projection".into());
        } else {
            lines.push(format!("Sources ({}):", self.sources.len()));
            for source in &self.sources {
                render_scope_lines(&mut lines, source, "source", self.capability.is_some());
            }
        }
        if self.runs.is_empty() {
            lines.push("Runs: none reported in the bounded projection".into());
        } else {
            lines.push(format!("Runs ({}):", self.runs.len()));
            for run in &self.runs {
                render_scope_lines(&mut lines, run, "run", self.capability.is_some());
            }
        }
        match &self.capability {
            Some(capability) => render_capability_lines(&mut lines, capability),
            None => lines.push(
                "Capability qualification: unavailable (no ER-07 report supplied); no live parity inferred."
                    .into(),
            ),
        }
        lines
    }

    pub fn render_text(&self) -> String {
        let mut text = self.render_lines().join("\n");
        text.push('\n');
        text
    }

    pub fn to_json_pretty(&self) -> Result<String, String> {
        let mut output = serde_json::to_string_pretty(self)
            .map_err(|error| format!("encode capture diagnostics failed: {error}"))?;
        output.push('\n');
        Ok(output)
    }
}

fn render_scope_lines(
    lines: &mut Vec<String>,
    scope: &CaptureScopeDiagnostics,
    prefix: &str,
    capability_supplied: bool,
) {
    lines.push(format!("  {}", scope_title(&scope.scope, prefix)));
    lines.push(format!("    Freshness: {}", scope.freshness.label()));
    lines.push(format!(
        "    Coverage: state {} · evidence {} · snapshot {} · retained observations {} · receipt sequence {}",
        capture_state_label(scope.state),
        coverage_state_label(scope.evidence_state),
        match scope.freshness.snapshot_id {
            Some(snapshot) => snapshot.to_string(),
            None => "unknown".to_owned(),
        },
        match scope.freshness.retained_observations {
            Some(retained) => retained.to_string(),
            None => "unknown".to_owned(),
        },
        match scope.freshness.receipt_sequence {
            Some(sequence) => sequence.to_string(),
            None => "unknown".to_owned(),
        }
    ));
    if !scope.classes.is_empty() {
        lines.push("    Classes:".into());
        for class in &scope.classes {
            lines.push(format!(
                "      - {}: {} · observed {} · expected {} · {} · {}",
                capture_class_label(class.class),
                capture_state_label(class.state),
                count_label(&class.observed),
                count_label(&class.expected),
                percent_text(&class.percent),
                class.note
            ));
        }
    }
    if scope.conditions.is_empty() {
        lines.push(
            "    Conditions: none recorded for this bounded scope; no global health claim".into(),
        );
    } else {
        lines.push("    Conditions:".into());
        for condition in &scope.conditions {
            let affected = if condition.affected_classes.is_empty() {
                "source-wide".to_owned()
            } else {
                condition
                    .affected_classes
                    .iter()
                    .map(|class| capture_class_label(*class))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            lines.push(format!(
                "      - {}: {} · affected: {} · Next: {}",
                condition.kind.label(),
                condition.detail,
                affected,
                condition.next_action
            ));
        }
    }
    let capability_text = match &scope.capability_link {
        Some(link) => link_label(link),
        None if capability_supplied => {
            "not linked to a capability descriptor; no live parity inferred".into()
        }
        None => "capability qualification unavailable; no live parity inferred".into(),
    };
    lines.push(format!("    Capability: {capability_text}"));
}

fn render_capability_lines(
    lines: &mut Vec<String>,
    capability: &CapabilityQualificationDiagnostics,
) {
    lines.push(
        "Capability qualification (ER-07 descriptors; metadata only; no live parity):".into(),
    );
    lines.push(format!(
        "  Summary: providers {} · cells {} · live-qualified {} · synthetic-only {} · unsupported {} · unknown {}",
        capability.summary.providers,
        capability.summary.cells,
        capability.summary.live_qualified,
        capability.summary.synthetic_only,
        capability.summary.unsupported,
        capability.summary.unknown
    ));
    lines.push(format!("  Note: {}", capability.note));
    for provider in &capability.providers {
        lines.push(format!(
            "  Provider {} ({}) · {}",
            provider.display_name,
            provider.plugin_id,
            origin_label(provider.origin)
        ));
        let evidence = EVIDENCE_DIMENSIONS
            .iter()
            .map(|dimension| {
                let provenance = provider
                    .dimension(*dimension)
                    .map_or(QualificationProvenance::Unknown, |entry| entry.provenance);
                format!("{} {}", dimension.label(), provenance.label())
            })
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("    Evidence: {evidence}"));
        let context = CONTEXT_DIMENSIONS
            .iter()
            .map(|dimension| {
                let provenance = provider
                    .dimension(*dimension)
                    .map_or(QualificationProvenance::Unknown, |entry| entry.provenance);
                format!("{} {}", dimension.label(), provenance.label())
            })
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("    Context: {context}"));
        let mut limitations = Vec::new();
        for dimension in &provider.dimensions {
            for limitation in &dimension.limitations {
                limitations.push(format!(
                    "{}: {}",
                    dimension.dimension.label(),
                    limitation.label()
                ));
            }
        }
        if !limitations.is_empty() {
            lines.push(format!("    Limitations: {}", limitations.join("; ")));
        }
    }
}

#[cfg(test)]
mod tests;
