//! Bounded metadata views shared by stores and readers.

use crate::metric::{MetricData, MetricFloat, MetricNumber, MetricPoint, MetricSeries};
use crate::{ExtensionId, ObservationKind, ReadSnapshot, TraceSpan, TraceStatus};
use serde::{Deserialize, Serialize};

pub const MAX_METRIC_HISTORY_PAGE: usize = 64;
pub const MAX_METRIC_SEARCH_BYTES: usize = 256;
pub const MAX_MCP_SEARCH_BYTES: usize = 256;

/// A metadata projection applied before the retained history page limit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryProjection {
    Activity,
    /// An exact trace returns only structural spans. The overview also
    /// includes reported progress.
    Traces {
        trace_id: Option<String>,
    },
    Progress {
        trace_id: Option<String>,
    },
    /// Literal, ASCII-case-insensitive search over the closed call metadata.
    Mcp {
        query: Option<String>,
    },
    Usage,
    Relationships,
    /// Current exact-session native lifecycle and threshold evidence.
    WorkflowAlerts,
    /// Latest admitted request, resolution, and lifecycle facts in the exact scope.
    RequestTransitions,
    /// Explicit approval requests, closures and allow/deny decisions.
    Permissions,
    /// Developer work-log evidence only: every kind that can become a
    /// work-log action. Usage, cost, metric, host and trace-internal
    /// records are excluded before the page limit so telemetry cannot
    /// crowd retained work out of a bounded page.
    WorkLog,
}

impl HistoryProjection {
    pub fn valid_mcp_query(query: &str) -> bool {
        !query.trim().is_empty()
            && query.len() <= MAX_MCP_SEARCH_BYTES
            && !query.chars().any(char::is_control)
    }
}

/// Local read port; intentionally separate from the closed wire projections.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FindingProjection {
    Failures(Option<FailureKind>),
    /// Also includes diagnostics, interrupted reviews, requests, and spans
    /// eligible for a separately bounded evaluation lookup.
    Findings {
        include_reviews: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Lifecycle,
    Tool,
    Mcp,
    Check,
    Trace,
    Log,
}

impl FailureKind {
    pub fn classify(kind: &ObservationKind) -> Option<(Self, &str, Option<&str>)> {
        Some(match kind {
            ObservationKind::Lifecycle { state, .. } if crate::is_failure_outcome(state) => {
                (Self::Lifecycle, state.as_str(), None)
            }
            ObservationKind::Tool {
                category, result, ..
            } if matches!(result.as_str(), "failed" | "denied") => {
                (Self::Tool, result.as_str(), Some(category.as_str()))
            }
            ObservationKind::McpCall { result, .. }
                if matches!(result.as_str(), "failed" | "denied") =>
            {
                (Self::Mcp, result.as_str(), None)
            }
            ObservationKind::Check { category, result } if result == "failed" => {
                (Self::Check, "failed", Some(category.as_str()))
            }
            ObservationKind::TraceSpan(span) if span.status == TraceStatus::Error => {
                (Self::Trace, "error", None)
            }
            ObservationKind::OtlpErrorLog(log) => (
                Self::Log,
                if log.severity_number >= 21 {
                    "fatal"
                } else {
                    "error"
                },
                None,
            ),
            ObservationKind::OtlpActivityLog(log) if log.reported_error => {
                (Self::Log, "error", None)
            }
            _ => return None,
        })
    }
}

/// Projection coverage describes retained, reported metadata at a watermark.
/// An observation scan can also contain revisions superseded on another page.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetainedFindingMode {
    Projected,
    BoundedScan,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricSeriesKey {
    pub source_id: ExtensionId,
    pub series_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricSeriesPosition {
    pub series: MetricSeriesKey,
    pub snapshot_id: ReadSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_filter: Option<ExtensionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricPointPosition {
    pub series: MetricSeriesKey,
    pub snapshot_id: ReadSnapshot,
    pub observed_at_unix_ns: u64,
    pub event_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MetricHistoryQuery {
    Series {
        source_id: Option<ExtensionId>,
        snapshot_id: Option<ReadSnapshot>,
        after: Option<MetricSeriesPosition>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search: Option<String>,
        limit: usize,
    },
    Points {
        series: MetricSeriesKey,
        snapshot_id: ReadSnapshot,
        before: Option<MetricPointPosition>,
        limit: usize,
    },
    Exemplar {
        point: MetricPointPosition,
        exemplar_index: usize,
    },
}

impl MetricHistoryQuery {
    pub fn valid_search(query: &str) -> bool {
        !query.trim().is_empty()
            && query.len() <= MAX_METRIC_SEARCH_BYTES
            && !query.chars().any(char::is_control)
    }

    pub fn source_id(&self) -> Option<&ExtensionId> {
        match self {
            Self::Series { source_id, .. } => source_id.as_ref(),
            Self::Points { series, .. } => Some(&series.source_id),
            Self::Exemplar { point, .. } => Some(&point.series.source_id),
        }
    }
}

/// Bounded latest-point value metadata for the metric catalog. Histogram
/// buckets, bounds and exemplars stay on the point detail read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricLatestValue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<MetricNumber>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum: Option<MetricFloat>,
    #[serde(default)]
    pub no_recorded_value: bool,
}

impl MetricLatestValue {
    pub fn from_data(data: &MetricData) -> Self {
        let mut value = Self {
            number: None,
            count: None,
            sum: None,
            no_recorded_value: false,
        };
        match data {
            MetricData::Gauge { value: number } | MetricData::Sum { value: number } => {
                value.number = *number;
            }
            MetricData::Histogram { count, sum, .. }
            | MetricData::ExponentialHistogram { count, sum, .. }
            | MetricData::Summary { count, sum, .. } => {
                value.count = *count;
                value.sum = *sum;
            }
        }
        value
    }

    pub fn from_data_with_flags(data: &MetricData, flags: u32) -> Self {
        let mut value = Self::from_data(data);
        // Mirrors agenturm_protocol::metric::NO_RECORDED_VALUE (bit 0).
        value.no_recorded_value = flags & 1 != 0;
        value
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricSeriesEntry {
    pub key: MetricSeriesKey,
    pub series: MetricSeries,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub latest_unix_ns: u64,
    /// Value of the point at `latest_unix_ns`; absent for older writers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_value: Option<MetricLatestValue>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricPointEntry {
    pub position: MetricPointPosition,
    pub point: MetricPoint,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricExemplarTrace {
    pub snapshot_id: ReadSnapshot,
    pub source_id: ExtensionId,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub worker_id: Option<String>,
    pub span: TraceSpan,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MetricHistoryPage {
    Series {
        snapshot_id: ReadSnapshot,
        rows: Vec<MetricSeriesEntry>,
        next: Option<MetricSeriesPosition>,
    },
    Points {
        snapshot_id: ReadSnapshot,
        rows: Vec<MetricPointEntry>,
        next: Option<MetricPointPosition>,
    },
    Exemplar {
        trace: Option<Box<MetricExemplarTrace>>,
    },
}

pub const USAGE_DAYS: usize = 7;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageHistoryQuery {
    pub source_id: Option<ExtensionId>,
    pub session_id: Option<String>,
    pub snapshot_id: Option<ReadSnapshot>,
    /// Exclusive UTC window end, usually the time the operator opened Usage.
    pub end_unix_ns: u64,
}

/// Integer decimal totals preserve the full range of several u64 reports.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageTotals {
    pub reports: usize,
    pub input_tokens: Option<String>,
    pub output_tokens: Option<String>,
    pub cache_read_tokens: Option<String>,
    pub cache_write_tokens: Option<String>,
    pub reasoning_output_tokens: Option<String>,
    pub total_tokens: Option<String>,
}

pub const MAX_USAGE_COST_CURRENCIES: usize = 16;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageCurrencyTotal {
    pub currency: String,
    pub nanounits: String,
    pub reports: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TraceUsageTotals {
    pub traces: usize,
    pub reported_error_traces: usize,
    /// Missing retained parents, explicit classification, or bounded membership.
    pub partial_traces: usize,
    pub traces_missing_exact_cost: usize,
    /// Per-counter representative span reports, never a mix with raw/native usage.
    pub tokens: UsageTotals,
    pub costs: Vec<UsageCurrencyTotal>,
    pub cost_currencies_truncated: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityLogTotals {
    pub logs: usize,
    pub reported_errors: usize,
    pub tokens: UsageTotals,
    pub costs: Vec<UsageCurrencyTotal>,
    pub cost_currencies_truncated: bool,
}

/// Nonduplicated combined evidence for one UTC day. Reports whose overlap
/// with the other producer layer can be established through exact
/// source/session identity are excluded and counted, never summed. Unattributed
/// telemetry carries no identity link and therefore contributes; that boundary
/// is disclosed rather than resolved by inference.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CombinedUsageTotals {
    /// Attributable, nonduplicated token reports from native and telemetry layers.
    pub tokens: UsageTotals,
    /// Trace and log-only cost evidence merged per currency. The two cohorts
    /// are disjoint by construction; native reports carry no cost.
    pub costs: Vec<UsageCurrencyTotal>,
    pub cost_currencies_truncated: bool,
    /// Native reports excluded because same-day telemetry is attributed to
    /// their exact source and session.
    pub excluded_native_reports: usize,
    /// Telemetry reports excluded because same-day native reports exist for
    /// their claimed source and session.
    pub excluded_telemetry_reports: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageDay {
    pub start_unix_ns: u64,
    pub native: UsageTotals,
    /// Producer span counters can overlap with native counters and with one
    /// another. Keep their observed sum separate from native reports.
    pub span: UsageTotals,
    pub traces: TraceUsageTotals,
    pub logs: Option<ActivityLogTotals>,
    /// Older attached receivers do not emit this block; it stays absent there
    /// instead of failing the page.
    #[serde(default)]
    pub combined: CombinedUsageTotals,
    pub retention_partial: bool,
    pub scan_partial: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UsageHistoryPage {
    pub snapshot_id: ReadSnapshot,
    pub end_unix_ns: u64,
    pub days: [UsageDay; USAGE_DAYS],
    pub retention_cutoff_unix_ns: u64,
    pub scan_limited: bool,
}
