//! Seven UTC calendar-day totals for one authorized retained history window.

use super::{
    Frame, KeyCode, LoadedView, MetricRow, Rect, label_style, panel, selection_style, theme,
    visible_text, wrap_display_width,
};
use agenturm_kernel::retained_history::{
    USAGE_DAYS, UsageCurrencyTotal, UsageDay, UsageHistoryPage, UsageTotals,
};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::collections::BTreeSet;

/// Token and cost accounting shared with session evidence readers.
///
/// Counters are reported independently by producers. A reported total is
/// authoritative; otherwise a total is derived from input plus output only.
/// Cache and reasoning counters are displayed as separate subsets and are
/// never added into the total a second time.
pub mod accounting {
    use agenturm_kernel::retained_history::UsageTotals;
    use agenturm_kernel::{NativeCostBasis, Observation, ObservationKind, ReportedCost};
    use std::collections::BTreeMap;

    pub fn parse_count(value: &Option<String>) -> Option<u128> {
        value.as_deref()?.parse().ok()
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub enum TotalSource {
        Reported,
        DerivedInputOutput,
        #[default]
        Unreported,
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub enum CacheRelation {
        /// No cache counter was reported.
        #[default]
        Absent,
        /// The reported total equals input plus output, so cached input sits
        /// inside the input counter rather than being added again.
        SubsetOfInput,
        /// The reported total explicitly includes separately-reported cache
        /// counters; they are still never added to the total again.
        IncludedSeparately,
        /// The producer's counters do not establish how cache overlaps input.
        Unknown,
    }

    /// Reconciles overlapping token counters without double counting.
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct TokenReconciliation {
        pub reports: usize,
        pub input: Option<u128>,
        pub output: Option<u128>,
        pub cache_read: Option<u128>,
        pub cache_write: Option<u128>,
        pub reasoning: Option<u128>,
        pub reported_total: Option<u128>,
        pub total: Option<u128>,
        pub total_source: TotalSource,
        pub cache_relation: CacheRelation,
        /// Input tokens excluding a known overlapping cache-read subset.
        pub uncached_input: Option<u128>,
    }

    impl TokenReconciliation {
        pub fn from_totals(totals: &UsageTotals) -> Self {
            let input = parse_count(&totals.input_tokens);
            let output = parse_count(&totals.output_tokens);
            let cache_read = parse_count(&totals.cache_read_tokens);
            let cache_write = parse_count(&totals.cache_write_tokens);
            let reasoning = parse_count(&totals.reasoning_output_tokens);
            let reported_total = parse_count(&totals.total_tokens);
            let derived = input
                .zip(output)
                .and_then(|(input, output)| input.checked_add(output));
            let total = reported_total.or(derived);
            let total_source = if reported_total.is_some() {
                TotalSource::Reported
            } else if derived.is_some() {
                TotalSource::DerivedInputOutput
            } else {
                TotalSource::Unreported
            };
            let cache_present = cache_read.is_some() || cache_write.is_some();
            let cache_sum = cache_read
                .unwrap_or(0)
                .saturating_add(cache_write.unwrap_or(0));
            let cache_relation = if !cache_present {
                CacheRelation::Absent
            } else if let (Some(total), Some(input), Some(output)) = (total, input, output) {
                if reported_total.is_none() {
                    CacheRelation::Unknown
                } else if total == input.saturating_add(output) {
                    CacheRelation::SubsetOfInput
                } else if cache_sum > 0
                    && total == input.saturating_add(output).saturating_add(cache_sum)
                {
                    CacheRelation::IncludedSeparately
                } else {
                    CacheRelation::Unknown
                }
            } else {
                CacheRelation::Unknown
            };
            let uncached_input = if cache_relation == CacheRelation::SubsetOfInput {
                input
                    .zip(cache_read)
                    .and_then(|(input, cached)| input.checked_sub(cached))
            } else {
                None
            };
            Self {
                reports: totals.reports,
                input,
                output,
                cache_read,
                cache_write,
                reasoning,
                reported_total,
                total,
                total_source,
                cache_relation,
                uncached_input,
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum TokenTemporality {
        /// Each report covers only new work since the previous report.
        Incremental,
        /// Each report replaces the previous running total.
        Cumulative,
    }

    /// Combine token reports according to their producer temporality.
    /// Incremental reports sum counterwise; cumulative snapshots use the
    /// newest report and are never summed together.
    pub fn reconcile_reports(
        reports: &[UsageTotals],
        temporality: TokenTemporality,
    ) -> TokenReconciliation {
        if reports.is_empty() {
            return TokenReconciliation::default();
        }
        match temporality {
            TokenTemporality::Cumulative => {
                let mut latest = reports.last().cloned().unwrap_or_default();
                latest.reports = 1;
                TokenReconciliation::from_totals(&latest)
            }
            TokenTemporality::Incremental => {
                let mut sums = [None::<u128>; 6];
                let mut every_total = true;
                let mut every_input_output = true;
                for report in reports {
                    if report.total_tokens.is_none() {
                        every_total = false;
                    }
                    if report.input_tokens.is_none() || report.output_tokens.is_none() {
                        every_input_output = false;
                    }
                    for (sum, value) in sums.iter_mut().zip(counter_values(report)) {
                        if let Some(value) = value {
                            *sum = Some(sum.unwrap_or(0).saturating_add(value));
                        }
                    }
                }
                let [input, output, cache_read, cache_write, reasoning, total] = sums;
                let totals = UsageTotals {
                    reports: reports.len(),
                    input_tokens: input.map(|v| v.to_string()),
                    output_tokens: output.map(|v| v.to_string()),
                    cache_read_tokens: cache_read.map(|v| v.to_string()),
                    cache_write_tokens: cache_write.map(|v| v.to_string()),
                    reasoning_output_tokens: reasoning.map(|v| v.to_string()),
                    // A partial sum of some reported totals is not a total.
                    total_tokens: (every_total && total.is_some())
                        .then(|| total.map(|v| v.to_string()))
                        .flatten(),
                };
                let mut reconciliation = TokenReconciliation::from_totals(&totals);
                if !every_input_output
                    && reconciliation.total_source == TotalSource::DerivedInputOutput
                {
                    reconciliation.total = None;
                    reconciliation.total_source = TotalSource::Unreported;
                }
                reconciliation
            }
        }
    }

    fn counter_values(totals: &UsageTotals) -> [Option<u128>; 6] {
        [
            parse_count(&totals.input_tokens),
            parse_count(&totals.output_tokens),
            parse_count(&totals.cache_read_tokens),
            parse_count(&totals.cache_write_tokens),
            parse_count(&totals.reasoning_output_tokens),
            parse_count(&totals.total_tokens),
        ]
    }

    /// How the producer obtained a cost amount. Reported, estimated and
    /// unknown-basis amounts are never merged into one figure.
    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    pub enum CostBasis {
        Reported,
        Estimated,
        Unknown,
    }

    impl CostBasis {
        pub fn label(self) -> &'static str {
            match self {
                Self::Reported => "Reported",
                Self::Estimated => "Estimated",
                Self::Unknown => "Basis unknown",
            }
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct CostTotal {
        pub currency: String,
        pub basis: CostBasis,
        pub nanounits: u128,
        pub reports: usize,
    }

    /// Per-currency, per-basis cost ledger. Currencies stay separate and an
    /// absent cost is `None`, which differs from a reported `Some(0)`.
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct CostLedger {
        entries: BTreeMap<(String, CostBasis), (u128, usize)>,
    }

    impl CostLedger {
        pub fn from_observations(rows: &[&Observation]) -> Self {
            let mut ledger = Self::default();
            for row in rows {
                if let ObservationKind::ReportedCost(cost) = &row.kind {
                    ledger.record(cost);
                }
            }
            ledger
        }

        pub fn record(&mut self, cost: &ReportedCost) {
            if !cost.is_valid() {
                return;
            }
            let basis = match cost.native_origin {
                Some(origin) if origin.basis == NativeCostBasis::Estimate => CostBasis::Estimated,
                Some(origin) if origin.basis == NativeCostBasis::ProviderReported => {
                    CostBasis::Reported
                }
                Some(_) => CostBasis::Unknown,
                None => CostBasis::Reported,
            };
            let entry = self
                .entries
                .entry((cost.currency.clone(), basis))
                .or_default();
            entry.0 = entry.0.saturating_add(u128::from(cost.nanounits));
            entry.1 += 1;
        }

        pub fn amount(&self, currency: &str, basis: CostBasis) -> Option<u128> {
            self.entries
                .get(&(currency.to_owned(), basis))
                .map(|(amount, _)| *amount)
        }

        pub fn totals(&self) -> Vec<CostTotal> {
            self.entries
                .iter()
                .map(|((currency, basis), (amount, reports))| CostTotal {
                    currency: currency.clone(),
                    basis: *basis,
                    nanounits: *amount,
                    reports: *reports,
                })
                .collect()
        }
    }
}

/// Whole-run session summary. Only exact session evidence contributes; absent
/// fields stay absent and are never inferred from prices or rates.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionUsageSummary {
    pub duration_ns: Option<u64>,
    /// Timer span was limited by the bounded read; duration is a lower bound.
    pub duration_partial: bool,
    pub tokens: accounting::TokenReconciliation,
    /// Reported, estimated and unknown-basis totals stay separate per currency.
    pub costs: Vec<accounting::CostTotal>,
    pub credits_nanocredits: Option<u128>,
    /// Raw session evidence was truncated; totals are a reported subset.
    pub partial: bool,
    /// True when computed from whole-session observations rather than the
    /// 7-day chart window fallback.
    pub whole_session: bool,
}

/// One exact session's usage attributed to a recorded project (or absent
/// project attribution). `project` is only set from an exact recorded session
/// project association; it is never guessed from session names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectUsageRecord {
    pub project: Option<String>,
    pub source_id: String,
    pub session_id: String,
    pub session_label: Option<String>,
    pub tokens: accounting::TokenReconciliation,
    pub costs: Vec<accounting::CostTotal>,
    pub credits_nanocredits: Option<u128>,
    pub partial: bool,
}

impl ProjectUsageRecord {
    pub fn key(&self) -> (String, String) {
        (self.source_id.clone(), self.session_id.clone())
    }
}

/// Project-level comparison over recorded sessions in the same 7 UTC day
/// window. Only comparable reported totals can be ranked; partial coverage is
/// labelled as a reported subset and unattributed sessions are never allocated
/// to a guessed project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectUsageRanking {
    pub records: Vec<ProjectUsageRecord>,
    pub partial: bool,
    pub period_days: usize,
}

impl Default for ProjectUsageRanking {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            partial: false,
            period_days: USAGE_DAYS,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageChartData {
    pub page: UsageHistoryPage,
    pub dates: [String; USAGE_DAYS],
    pub scope: String,
    pub session: Option<SessionUsageSummary>,
    pub project_ranking: Option<ProjectUsageRanking>,
}

pub struct UsageChart {
    data: UsageChartData,
    mode: Mode,
    counter: Counter,
    measure: Measure,
    currency: usize,
    view: View,
    ranking_cursor: usize,
    ranking_open: Option<RankingOpen>,
    open_session: Option<(String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RankingOpen {
    Project(String),
    Unattributed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum View {
    #[default]
    Chart,
    List,
    Ranking,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Mode {
    /// Nonduplicated evidence: overlapping producer reports at the same exact
    /// source/session identity are excluded and counted, never summed.
    #[default]
    Combined,
    Native,
    RawSpan,
    Traces,
    ActivityLogs,
}

impl Mode {
    const ALL: [Self; 5] = [
        Self::Combined,
        Self::Native,
        Self::RawSpan,
        Self::Traces,
        Self::ActivityLogs,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Combined => "Combined · nonduplicated evidence",
            Self::Native => "Native usage reports",
            Self::RawSpan => "Span reports may overlap",
            Self::Traces => "Retained trace summaries",
            Self::ActivityLogs => "Recorded log-only activity",
        }
    }

    fn tokens(self, day: &UsageDay) -> Option<&UsageTotals> {
        match self {
            Self::Combined => Some(&day.combined.tokens),
            Self::Native => Some(&day.native),
            Self::RawSpan => Some(&day.span),
            Self::Traces => Some(&day.traces.tokens),
            Self::ActivityLogs => day.logs.as_ref().map(|logs| &logs.tokens),
        }
    }

    fn costs(self, day: &UsageDay) -> &[UsageCurrencyTotal] {
        match self {
            Self::Combined => &day.combined.costs,
            Self::Traces => &day.traces.costs,
            Self::ActivityLogs => day.logs.as_ref().map_or(&[], |logs| &logs.costs),
            _ => &[],
        }
    }

    fn has_reports(self, day: &UsageDay) -> bool {
        match self {
            Self::Combined => {
                day.combined.tokens.reports > 0
                    || !day.combined.costs.is_empty()
                    || day.combined.tokens.total_tokens.is_some()
            }
            Self::Native => day.native.reports > 0,
            Self::RawSpan => day.span.reports > 0,
            Self::Traces => day.traces.traces > 0 || day.traces.tokens.reports > 0,
            Self::ActivityLogs => day.logs.as_ref().is_some_and(|logs| logs.logs > 0),
        }
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Measure {
    #[default]
    Tokens,
    Cost,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Counter {
    #[default]
    Input,
    Output,
    Total,
    CacheRead,
    CacheWrite,
    Reasoning,
}

impl Counter {
    const ALL: [Self; 6] = [
        Self::Input,
        Self::Output,
        Self::Total,
        Self::CacheRead,
        Self::CacheWrite,
        Self::Reasoning,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Input => "Input tokens",
            Self::Output => "Output tokens",
            Self::Total => "Total tokens",
            Self::CacheRead => "Cache read tokens",
            Self::CacheWrite => "Cache write tokens",
            Self::Reasoning => "Reasoning output tokens",
        }
    }

    fn value(self, totals: &UsageTotals) -> Option<u128> {
        let reconciliation = accounting::TokenReconciliation::from_totals(totals);
        match self {
            Self::Input => reconciliation.input,
            Self::Output => reconciliation.output,
            Self::Total => reconciliation.total,
            Self::CacheRead => reconciliation.cache_read,
            Self::CacheWrite => reconciliation.cache_write,
            Self::Reasoning => reconciliation.reasoning,
        }
    }
}

struct TrendCell {
    index: usize,
    value: u128,
    gap_before: usize,
    trend: Option<String>,
}

struct RankingGroup {
    key: Option<String>,
    label: String,
    records: Vec<usize>,
    score: Option<u128>,
    complete: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RankingRow {
    Group(usize),
    Session { group: usize, record: usize },
}

impl SessionUsageSummary {
    /// Compact lines for the default chart surface; exact lines use full
    /// decimal token counts and every currency/basis total. Absent cost,
    /// duration or tokens remain explicitly unrecorded instead of zero.
    pub fn lines(&self, exact: bool) -> Vec<String> {
        let mut lines = Vec::new();
        let mut period = if self.whole_session {
            "Whole session".to_owned()
        } else {
            "7-day window".to_owned()
        };
        if self.partial {
            period.push_str(" · reported subset");
        }
        let duration = match self.duration_ns {
            Some(ns) => format!(
                "{}{}",
                if self.duration_partial { "≥" } else { "" },
                format_duration_ns(ns)
            ),
            None => "not recorded".into(),
        };
        lines.push(format!("{period} · Duration {duration}"));
        lines.push(format!("Tokens · {}", token_summary(&self.tokens, exact)));
        let mut costs = self.costs.clone();
        costs.sort_by(|left, right| {
            left.currency
                .cmp(&right.currency)
                .then_with(|| left.basis.cmp(&right.basis))
        });
        if costs.is_empty() {
            lines.push("Cost · not recorded".into());
        } else {
            let values: Vec<String> = costs
                .iter()
                .map(|cost| {
                    format!(
                        "{} {}",
                        format_cost(cost.nanounits, exact),
                        cost_label(cost)
                    )
                })
                .collect();
            lines.push(format!("Cost · {}", values.join(" · ")));
        }
        if let Some(credits) = self.credits_nanocredits {
            lines.push(format!("Credits · {}", format_nanounits(credits)));
        }
        lines
    }
}

impl ProjectUsageRanking {
    pub fn attributed_sessions(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.project.is_some())
            .count()
    }

    pub fn unattributed_sessions(&self) -> usize {
        self.records
            .iter()
            .filter(|record| record.project.is_none())
            .count()
    }
}

fn project_labels(records: &[ProjectUsageRecord]) -> std::collections::BTreeMap<String, String> {
    let mut keys = BTreeSet::new();
    for record in records {
        if let Some(project) = &record.project {
            keys.insert(project.clone());
        }
    }
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for key in &keys {
        let base = project_basename(key);
        *counts.entry(base).or_default() += 1;
    }
    keys.into_iter()
        .map(|key| {
            let base = project_basename(&key);
            let label = if counts.get(&base).copied().unwrap_or(0) > 1 {
                format!("{base} · {}", short_project_path(&key))
            } else {
                base
            };
            (key, label)
        })
        .collect()
}

fn project_basename(project: &str) -> String {
    let trimmed = project.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(trimmed)
        .to_owned()
}

fn short_project_path(project: &str) -> String {
    let parts: Vec<_> = project
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .filter(|part| !part.is_empty())
        .take(2)
        .collect();
    if parts.len() == 2 {
        format!("{}/{}", parts[1], parts[0])
    } else {
        project.to_owned()
    }
}

fn compact_number(value: u128) -> String {
    const UNITS: [(u128, &str); 4] = [
        (1_000_000_000_000, "T"),
        (1_000_000_000, "B"),
        (1_000_000, "M"),
        (1_000, "k"),
    ];
    for (size, suffix) in UNITS {
        if value >= size {
            let whole = value / size;
            let tenths = (value % size) * 10 / size;
            return if tenths == 0 {
                format!("{whole}{suffix}")
            } else {
                format!("{whole}.{tenths}{suffix}")
            };
        }
    }
    value.to_string()
}

fn format_cost(nanounits: u128, exact: bool) -> String {
    if exact {
        return format_nanounits(nanounits);
    }
    if nanounits >= 1_000_000_000_000 {
        return compact_number(nanounits / 1_000_000_000);
    }
    format_nanounits(nanounits)
}

fn basis_label(basis: accounting::CostBasis) -> &'static str {
    match basis {
        accounting::CostBasis::Reported => "reported",
        accounting::CostBasis::Estimated => "estimated",
        accounting::CostBasis::Unknown => "basis unknown",
    }
}

fn cost_label(cost: &accounting::CostTotal) -> String {
    format!("{} {}", cost.currency, basis_label(cost.basis))
}

fn format_duration_ns(nanos: u64) -> String {
    if nanos < 1_000 {
        return format!("{nanos}ns");
    }
    if nanos < 1_000_000_000 {
        let millis = nanos / 1_000_000;
        return if millis < 1000 {
            format!("{millis}ms")
        } else {
            let seconds = millis / 1000;
            let rest = millis % 1000;
            if rest == 0 {
                format!("{seconds}s")
            } else {
                format!("{seconds}.{:03}s", rest)
                    .trim_end_matches('0')
                    .to_owned()
            }
        };
    }
    let seconds = nanos / 1_000_000_000;
    if seconds < 60 {
        let frac = (nanos % 1_000_000_000) / 100_000_000;
        return if frac == 0 {
            format!("{seconds}s")
        } else {
            format!("{seconds}.{frac}s")
        };
    }
    if seconds < 3600 {
        return format!("{}m {}s", seconds / 60, seconds % 60);
    }
    if seconds < 86_400 {
        return format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60);
    }
    format!("{}d {}h", seconds / 86_400, (seconds % 86_400) / 3600)
}

fn token_summary(tokens: &accounting::TokenReconciliation, exact: bool) -> String {
    let number = |value: u128| {
        if exact {
            value.to_string()
        } else {
            compact_number(value)
        }
    };
    let mut parts = Vec::new();
    if let Some(value) = tokens.input {
        parts.push(format!("in {}", number(value)));
    }
    if let Some(value) = tokens.output {
        parts.push(format!("out {}", number(value)));
    }
    if let Some(value) = tokens.cache_read {
        let suffix = match tokens.cache_relation {
            accounting::CacheRelation::SubsetOfInput => " (subset)",
            accounting::CacheRelation::IncludedSeparately => " (included)",
            accounting::CacheRelation::Unknown => " (subset unverified)",
            accounting::CacheRelation::Absent => "",
        };
        parts.push(format!("cache read {}{suffix}", number(value)));
    }
    if let Some(value) = tokens.cache_write {
        let suffix = match tokens.cache_relation {
            accounting::CacheRelation::SubsetOfInput
            | accounting::CacheRelation::IncludedSeparately => " (subset)",
            _ => "",
        };
        parts.push(format!("cache write {}{suffix}", number(value)));
    }
    if let Some(value) = tokens.reasoning {
        parts.push(format!("reasoning {}", number(value)));
    }
    if let Some(value) = tokens.total {
        let suffix = if tokens.total_source == accounting::TotalSource::DerivedInputOutput {
            " (input + output)"
        } else {
            ""
        };
        parts.push(format!("total {}{suffix}", number(value)));
    }
    if parts.is_empty() {
        "not recorded".into()
    } else {
        parts.join(" · ")
    }
}

impl UsageChart {
    pub fn new(data: UsageChartData) -> Self {
        let mut chart = Self {
            data,
            mode: Mode::default(),
            counter: Counter::default(),
            measure: Measure::default(),
            currency: 0,
            view: View::default(),
            ranking_cursor: 0,
            ranking_open: None,
            open_session: None,
        };
        chart.normalize_counter();
        chart
    }

    /// Exact source/session selected from the project ranking, for the shell
    /// to open the matching session Usage scope.
    pub fn take_open_session(&mut self) -> Option<(String, String)> {
        self.open_session.take()
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('v') => {
                self.view = match self.view {
                    View::Chart => View::List,
                    View::List if self.data.project_ranking.is_some() => View::Ranking,
                    View::List | View::Ranking => View::Chart,
                };
                self.ranking_cursor = 0;
                self.ranking_open = None;
            }
            KeyCode::Char('s') => {
                let modes = self.available_modes();
                if modes.len() > 1 {
                    let position = modes
                        .iter()
                        .position(|mode| *mode == self.mode)
                        .map_or(0, |index| (index + 1) % modes.len());
                    self.mode = modes[position];
                }
                self.measure = Measure::Tokens;
                self.currency = 0;
                self.counter = Counter::default();
                self.normalize_counter();
            }
            KeyCode::Char('t') => {
                self.measure = Measure::Tokens;
                let counters = self.available_counters();
                if counters.len() > 1 {
                    let position = counters
                        .iter()
                        .position(|counter| *counter == self.counter)
                        .map_or(0, |index| (index + 1) % counters.len());
                    self.counter = counters[position];
                }
            }
            KeyCode::Char('n') => {
                self.measure = match self.measure {
                    Measure::Tokens => Measure::Cost,
                    Measure::Cost => Measure::Tokens,
                };
                self.currency = 0;
            }
            KeyCode::Char('C') if matches!(self.measure, Measure::Cost) => {
                let count = self.available_currencies();
                if count > 1 {
                    self.currency = (self.currency + 1) % count;
                }
            }
            KeyCode::Up | KeyCode::Char('k') if self.view == View::Ranking => {
                self.ranking_cursor = self.ranking_cursor.saturating_sub(1);
                self.sync_ranking_cursor();
            }
            KeyCode::Down | KeyCode::Char('j') if self.view == View::Ranking => {
                let last = self.ranking_visible_rows().len().saturating_sub(1);
                self.ranking_cursor = (self.ranking_cursor + 1).min(last);
            }
            KeyCode::Home if self.view == View::Ranking => {
                self.ranking_cursor = 0;
            }
            KeyCode::End if self.view == View::Ranking => {
                self.ranking_cursor = self.ranking_visible_rows().len().saturating_sub(1);
            }
            KeyCode::Enter if self.view == View::Ranking => {
                self.ranking_enter();
            }
            _ => return false,
        }
        true
    }

    fn available_currencies(&self) -> usize {
        if self.view == View::Ranking {
            self.ranking_currencies().len()
        } else {
            self.currencies().len()
        }
    }

    fn ranking_currencies(&self) -> BTreeSet<String> {
        self.data
            .project_ranking
            .as_ref()
            .map(|ranking| {
                ranking
                    .records
                    .iter()
                    .flat_map(|record| record.costs.iter().map(|cost| cost.currency.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn ranking_currency(&self) -> Option<String> {
        if !matches!(self.measure, Measure::Cost) {
            return None;
        }
        let currencies = self.ranking_currencies();
        currencies
            .iter()
            .nth(self.currency)
            .or_else(|| currencies.iter().next())
            .cloned()
    }

    fn session_lines(&self) -> Vec<String> {
        self.data
            .session
            .as_ref()
            .map(|summary| summary.lines(false))
            .unwrap_or_default()
    }

    fn ranking_groups(&self) -> Vec<RankingGroup> {
        let Some(ranking) = &self.data.project_ranking else {
            return Vec::new();
        };
        let labels = project_labels(&ranking.records);
        let mut by_project: std::collections::BTreeMap<Option<String>, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (index, record) in ranking.records.iter().enumerate() {
            by_project
                .entry(record.project.clone())
                .or_default()
                .push(index);
        }
        let mut attributed = Vec::new();
        let mut unattributed = None;
        for (project, records) in by_project {
            let (label, score, complete) = match &project {
                Some(project) => {
                    let mut score = Some(0_u128);
                    let mut complete = true;
                    for &index in &records {
                        match self.record_metric(&ranking.records[index]) {
                            Some(value) => {
                                if let Some(sum) = score.as_mut() {
                                    *sum = sum.saturating_add(value);
                                }
                            }
                            None => {
                                score = None;
                                complete = false;
                            }
                        }
                        if ranking.records[index].partial {
                            complete = false;
                        }
                    }
                    if score.is_none() {
                        complete = false;
                    }
                    (
                        labels
                            .get(project)
                            .cloned()
                            .unwrap_or_else(|| project.clone()),
                        score,
                        complete && !ranking.partial && !records.is_empty(),
                    )
                }
                None => {
                    let mut score = Some(0_u128);
                    for &index in &records {
                        match self.record_metric(&ranking.records[index]) {
                            Some(value) => {
                                if let Some(sum) = score.as_mut() {
                                    *sum = sum.saturating_add(value);
                                }
                            }
                            None => {
                                score = None;
                            }
                        }
                    }
                    ("Unattributed sessions".into(), score, false)
                }
            };
            let group = RankingGroup {
                key: project.clone(),
                label,
                records,
                score,
                complete,
            };
            if project.is_some() {
                attributed.push(group);
            } else {
                unattributed = Some(group);
            }
        }
        attributed.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.label.cmp(&right.label))
        });
        if let Some(unattributed) = unattributed {
            attributed.push(unattributed);
        }
        attributed
    }

    fn record_metric(&self, record: &ProjectUsageRecord) -> Option<u128> {
        match self.measure {
            Measure::Tokens => record.tokens.total,
            Measure::Cost => {
                let currency = self.ranking_currency()?;
                record
                    .costs
                    .iter()
                    .find(|cost| {
                        cost.currency == currency && cost.basis == accounting::CostBasis::Reported
                    })
                    .map(|cost| cost.nanounits)
            }
        }
    }

    fn ranking_metric_label(&self) -> String {
        match self.measure {
            Measure::Tokens => "total tokens".into(),
            Measure::Cost => self.ranking_currency().map_or_else(
                || "reported cost (currency not recorded)".into(),
                |currency| format!("reported {currency} cost"),
            ),
        }
    }

    fn ranking_complete(&self, groups: &[RankingGroup]) -> bool {
        let Some(ranking) = &self.data.project_ranking else {
            return false;
        };
        let attributed: Vec<_> = groups.iter().filter(|group| group.key.is_some()).collect();
        !ranking.partial
            && attributed.len() >= 2
            && groups.len() == attributed.len()
            && attributed
                .iter()
                .all(|group| group.complete && group.score.is_some())
    }

    fn ranking_note(&self, groups: &[RankingGroup]) -> String {
        let Some(ranking) = &self.data.project_ranking else {
            return "No project usage recorded in this window.".into();
        };
        let unattributed = groups.iter().filter(|g| g.key.is_none()).count();
        let sessions: usize = groups
            .iter()
            .filter(|g| g.key.is_some())
            .map(|g| g.records.len())
            .sum();
        let mut note = format!(
            "Period · {} UTC days · recorded projects only",
            ranking.period_days.max(1)
        );
        if ranking.partial {
            note.push_str(" · partial loaded page");
        }
        if unattributed > 0 || sessions == 0 {
            let missing: usize = groups
                .iter()
                .filter(|g| g.key.is_none())
                .map(|g| g.records.len())
                .sum();
            if missing > 0 {
                note.push_str(&format!(
                    " · reported subset · {missing} session(s) without recorded project excluded"
                ));
            } else {
                note.push_str(" · no session has a recorded project");
            }
        }
        note
    }

    fn ranking_header(&self, groups: &[RankingGroup]) -> String {
        let attributed = groups.iter().filter(|g| g.key.is_some()).count();
        if self.ranking_complete(groups) {
            format!(
                "Ranked by {} · {attributed} comparable recorded projects",
                self.ranking_metric_label()
            )
        } else if attributed == 1 {
            format!(
                "One recorded project with usage · {} · no comparable ranking",
                self.ranking_metric_label()
            )
        } else if attributed == 0 {
            "No recorded project attribution".into()
        } else {
            format!(
                "Reported subset · ordered by {} · not a complete ranking",
                self.ranking_metric_label()
            )
        }
    }

    fn ranking_visible_rows(&self) -> Vec<RankingRow> {
        let groups = self.ranking_groups();
        let mut rows = Vec::new();
        for (group_index, group) in groups.iter().enumerate() {
            rows.push(RankingRow::Group(group_index));
            let open = match (&group.key, &self.ranking_open) {
                (Some(key), Some(RankingOpen::Project(open))) => key == open,
                (None, Some(RankingOpen::Unattributed)) => true,
                _ => false,
            };
            if open {
                for &record_index in &group.records {
                    rows.push(RankingRow::Session {
                        group: group_index,
                        record: record_index,
                    });
                }
            }
        }
        rows
    }

    fn sync_ranking_cursor(&mut self) {
        let last = self.ranking_visible_rows().len().saturating_sub(1);
        self.ranking_cursor = self.ranking_cursor.min(last);
    }

    fn ranking_enter(&mut self) {
        let rows = self.ranking_visible_rows();
        let Some(row) = rows.get(self.ranking_cursor).copied() else {
            return;
        };
        let groups = self.ranking_groups();
        match row {
            RankingRow::Group(group_index) => {
                let Some(group) = groups.get(group_index) else {
                    return;
                };
                let same = match (&group.key, &self.ranking_open) {
                    (Some(key), Some(RankingOpen::Project(open))) => key == open,
                    (None, Some(RankingOpen::Unattributed)) => true,
                    _ => false,
                };
                self.ranking_open = if same {
                    None
                } else {
                    Some(match &group.key {
                        Some(key) => RankingOpen::Project(key.clone()),
                        None => RankingOpen::Unattributed,
                    })
                };
            }
            RankingRow::Session { record, .. } => {
                if let Some(record) = self
                    .data
                    .project_ranking
                    .as_ref()
                    .and_then(|ranking| ranking.records.get(record))
                {
                    self.open_session = Some((record.source_id.clone(), record.session_id.clone()));
                }
            }
        }
    }

    fn available_modes(&self) -> Vec<Mode> {
        let modes: Vec<_> = Mode::ALL
            .into_iter()
            .filter(|mode| self.data.page.days.iter().any(|day| mode.has_reports(day)))
            .collect();
        if modes.is_empty() {
            vec![Mode::Combined]
        } else {
            modes
        }
    }

    fn available_counters(&self) -> Vec<Counter> {
        let counters: Vec<_> = Counter::ALL
            .into_iter()
            .filter(|counter| {
                self.data.page.days.iter().any(|day| {
                    self.mode
                        .tokens(day)
                        .is_some_and(|totals| counter.value(totals).is_some())
                })
            })
            .collect();
        if counters.is_empty() {
            vec![Counter::Input]
        } else {
            counters
        }
    }

    fn normalize_counter(&mut self) {
        let counters = self.available_counters();
        if !counters.contains(&self.counter) {
            self.counter = counters.first().copied().unwrap_or(Counter::Input);
        }
    }

    fn currencies(&self) -> BTreeSet<&str> {
        self.data
            .page
            .days
            .iter()
            .flat_map(|day| {
                self.mode
                    .costs(day)
                    .iter()
                    .map(|total| total.currency.as_str())
            })
            .collect()
    }

    fn currency(&self) -> Option<&str> {
        if !matches!(self.measure, Measure::Cost) {
            return None;
        }
        self.currencies()
            .into_iter()
            .nth(self.currency)
            .or_else(|| self.currencies().into_iter().next())
    }

    fn label(&self, currency: Option<&str>) -> String {
        match self.measure {
            Measure::Tokens => self.counter.label().into(),
            Measure::Cost => currency.map_or_else(
                || "Reported cost · currency unreported".into(),
                |unit| format!("{unit} reported cost"),
            ),
        }
    }

    fn value(&self, day: &UsageDay, currency: Option<&str>) -> Option<u128> {
        match self.measure {
            Measure::Tokens => {
                let totals = self.mode.tokens(day)?;
                self.counter.value(totals)
            }
            Measure::Cost => {
                let unit = currency?;
                self.mode
                    .costs(day)
                    .iter()
                    .find(|entry| entry.currency == unit)?
                    .nanounits
                    .parse()
                    .ok()
            }
        }
    }

    fn display(&self, value: Option<u128>) -> String {
        let Some(value) = value else {
            return "—".into();
        };
        if matches!(self.measure, Measure::Cost) {
            format_nanounits(value)
        } else {
            value.to_string()
        }
    }

    fn incomplete(&self, day: &UsageDay) -> bool {
        matches!(self.mode, Mode::Traces) && day.traces.partial_traces != 0
            || matches!(self.measure, Measure::Cost)
                && match self.mode {
                    Mode::Traces => day.traces.cost_currencies_truncated,
                    Mode::ActivityLogs => day
                        .logs
                        .as_ref()
                        .is_some_and(|logs| logs.cost_currencies_truncated),
                    Mode::Combined => day.combined.cost_currencies_truncated,
                    _ => false,
                }
    }

    fn partial_marker(&self, day: &UsageDay, index: usize) -> &'static str {
        if index + 1 == USAGE_DAYS {
            "†"
        } else if day.retention_partial || day.scan_partial {
            "*"
        } else if self.incomplete(day) {
            "‡"
        } else {
            ""
        }
    }

    fn flags_suffix(&self, day: &UsageDay, index: usize) -> String {
        let mut value = String::new();
        if index + 1 == USAGE_DAYS {
            value.push_str(" · Today to capture time");
        }
        if day.retention_partial {
            value.push_str(" · Retention cutoff");
        }
        if day.scan_partial {
            value.push_str(" · Scan limit");
        }
        if self.incomplete(day) {
            value.push_str(" · Incomplete retained telemetry");
        }
        value
    }

    fn has_coverage_flags(&self, currency: Option<&str>) -> bool {
        self.populated(currency).iter().any(|&(index, _)| {
            let day = &self.data.page.days[index];
            index + 1 == USAGE_DAYS
                || day.retention_partial
                || day.scan_partial
                || self.incomplete(day)
        })
    }

    fn populated(&self, currency: Option<&str>) -> Vec<(usize, u128)> {
        self.data
            .page
            .days
            .iter()
            .enumerate()
            .filter_map(|(index, day)| self.value(day, currency).map(|value| (index, value)))
            .collect()
    }

    fn trend_cells(&self, populated: &[(usize, u128)]) -> Vec<TrendCell> {
        let show_trends = populated.len() >= 2;
        populated
            .iter()
            .enumerate()
            .map(|(position, &(index, value))| {
                let previous = position.checked_sub(1).map(|prior| populated[prior]);
                let gap_before = previous.map_or(0, |(prior, _)| index.saturating_sub(prior + 1));
                let trend = if !show_trends {
                    None
                } else {
                    match previous {
                        None => Some("start".to_owned()),
                        Some((prior, prior_value)) if index == prior + 1 => {
                            Some(trend_label(prior_value, value))
                        }
                        Some(_) => Some("gap · no trend".to_owned()),
                    }
                };
                let gap_before = if show_trends && position > 0 {
                    gap_before
                } else {
                    0
                };
                TrendCell {
                    index,
                    value,
                    gap_before,
                    trend,
                }
            })
            .collect()
    }

    fn empty_reason(&self) -> String {
        let limited = self.data.page.scan_limited
            || self
                .data
                .page
                .days
                .iter()
                .any(|day| day.retention_partial || day.scan_partial);
        match (self.measure, limited) {
            (Measure::Tokens, false) => {
                format!(
                    "No {} reported in this 7-day window.",
                    self.counter.label().to_lowercase()
                )
            }
            (Measure::Tokens, true) => format!(
                "No {} reported within the retained, scan-limited window.",
                self.counter.label().to_lowercase()
            ),
            (Measure::Cost, false) => "No reported cost in this 7-day window.".into(),
            (Measure::Cost, true) => {
                "No reported cost within the retained, scan-limited window.".into()
            }
        }
    }

    fn gap_text(days: usize) -> String {
        if days == 1 {
            "··· gap · 1 day without reported data".into()
        } else {
            format!("··· gap · {days} days without reported data")
        }
    }

    fn ranking_loaded_view(&self) -> LoadedView {
        let Some(ranking) = &self.data.project_ranking else {
            return LoadedView {
                title: "Usage · 7 UTC days · project ranking".into(),
                scope: self.data.scope.clone(),
                rows: vec![MetricRow {
                    label: "Ranking".into(),
                    value: "No recorded project usage in this window.".into(),
                }],
                truncated: false,
            };
        };
        let groups = self.ranking_groups();
        let mut rows = Vec::new();
        for group in &groups {
            let mut value = format!(
                "{} session(s) · {}",
                group.records.len(),
                self.group_metric_value(group, true)
            );
            if let Some(note) = self.group_cost_note(group, true) {
                value.push_str(" · ");
                value.push_str(&note);
            }
            if !group.complete && group.key.is_some() {
                value.push_str(" · reported subset");
            }
            rows.push(MetricRow {
                label: group.label.clone(),
                value,
            });
            let open = match (&group.key, &self.ranking_open) {
                (Some(key), Some(RankingOpen::Project(open))) => key == open,
                (None, Some(RankingOpen::Unattributed)) => true,
                _ => false,
            };
            if open {
                for &index in &group.records {
                    let Some(record) = ranking.records.get(index) else {
                        continue;
                    };
                    let label = record
                        .session_label
                        .clone()
                        .unwrap_or_else(|| "Unlabeled session".into());
                    let mut value = format!(
                        "{} · {} / {} · {}",
                        record.project.as_deref().unwrap_or("no recorded project"),
                        record.source_id,
                        record.session_id,
                        self.record_metric_value(record, true)
                    );
                    if let Some(note) = self.record_cost_note(record, true) {
                        value.push_str(" · ");
                        value.push_str(&note);
                    }
                    if record.partial {
                        value.push_str(" · reported subset");
                    }
                    rows.push(MetricRow { label, value });
                }
            }
        }
        if rows.is_empty() {
            rows.push(MetricRow {
                label: "Ranking".into(),
                value: "No recorded project usage in this window.".into(),
            });
        }
        LoadedView {
            title: format!(
                "Usage · 7 UTC days · project ranking · {}",
                self.ranking_metric_label()
            ),
            scope: format!(
                "{} · {} · {}",
                self.data.scope,
                self.ranking_note(&groups),
                self.ranking_header(&groups)
            ),
            rows,
            truncated: ranking.partial || groups.iter().any(|group| !group.complete),
        }
    }

    pub(super) fn loaded_view(&self) -> LoadedView {
        if self.view == View::Ranking {
            return self.ranking_loaded_view();
        }
        let mode = self.mode.label();
        let currency = self.currency();
        let populated = self.populated(currency);
        let cells = self.trend_cells(&populated);
        let view = match self.view {
            View::Chart => "chart",
            View::List => "list",
            View::Ranking => "ranking",
        };
        let basis = match self.measure {
            Measure::Cost => " · reported cost only; estimated costs are not mixed in",
            Measure::Tokens if self.counter == Counter::Total => {
                " · total = reported total or input + output; cache stays separate"
            }
            Measure::Tokens => "",
        };
        let summary_rows: Vec<MetricRow> = self
            .data
            .session
            .as_ref()
            .map(|summary| {
                summary
                    .lines(true)
                    .into_iter()
                    .map(|line| MetricRow {
                        label: "Session summary".into(),
                        value: line,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if populated.is_empty() {
            let mut rows = summary_rows;
            rows.push(MetricRow {
                label: "Window".into(),
                value: self.empty_reason(),
            });
            return LoadedView {
                title: format!("Usage · 7 UTC days · {}", self.label(currency)),
                scope: format!("{} · {mode} · {view} view{basis}", self.data.scope),
                rows,
                truncated: false,
            };
        }
        let mut truncated = false;
        let mut rows = summary_rows;
        rows.extend(cells.iter().map(|cell| {
            let day = &self.data.page.days[cell.index];
            let mut value = self.display(Some(cell.value));
            if self.measure == Measure::Tokens
                && self.counter == Counter::Total
                && let Some(totals) = self.mode.tokens(day)
            {
                let reconciliation = accounting::TokenReconciliation::from_totals(totals);
                if reconciliation.total_source == accounting::TotalSource::DerivedInputOutput {
                    value.push_str(" · derived input + output");
                }
            }
            value.push_str(&self.flags_suffix(day, cell.index));
            if let Some(trend) = &cell.trend {
                value.push_str(&format!(" · {trend}"));
            }
            truncated |= day.retention_partial || day.scan_partial || self.incomplete(day);
            MetricRow {
                label: self.data.dates[cell.index].clone(),
                value,
            }
        }));
        LoadedView {
            title: format!("Usage · 7 UTC days · {}", self.label(currency)),
            scope: format!("{} · {mode} · {view} view{basis}", self.data.scope),
            rows,
            truncated,
        }
    }

    fn aggregate_record_costs(records: &[&ProjectUsageRecord]) -> Vec<accounting::CostTotal> {
        let mut totals: std::collections::BTreeMap<(String, accounting::CostBasis), (u128, usize)> =
            std::collections::BTreeMap::new();
        for record in records {
            for cost in &record.costs {
                let entry = totals
                    .entry((cost.currency.clone(), cost.basis))
                    .or_default();
                entry.0 = entry.0.saturating_add(cost.nanounits);
                entry.1 = entry.1.saturating_add(cost.reports);
            }
        }
        totals
            .into_iter()
            .map(
                |((currency, basis), (nanounits, reports))| accounting::CostTotal {
                    currency,
                    basis,
                    nanounits,
                    reports,
                },
            )
            .collect()
    }

    fn format_cost_list(&self, costs: &[accounting::CostTotal], exact: bool) -> Option<String> {
        if costs.is_empty() {
            return None;
        }
        Some(
            costs
                .iter()
                .map(|cost| {
                    format!(
                        "{} {}",
                        format_cost(cost.nanounits, exact),
                        cost_label(cost)
                    )
                })
                .collect::<Vec<_>>()
                .join(" · "),
        )
    }

    fn group_metric_value(&self, group: &RankingGroup, exact: bool) -> String {
        match self.measure {
            Measure::Tokens => match group.score {
                Some(value) => format!(
                    "{} total tokens",
                    if exact {
                        value.to_string()
                    } else {
                        compact_number(value)
                    }
                ),
                None => "total tokens not recorded".into(),
            },
            Measure::Cost => match group.score {
                Some(value) => format!(
                    "{} reported",
                    self.ranking_currency().map_or_else(
                        || format_cost(value, exact),
                        |currency| format!("{} {currency}", format_cost(value, exact))
                    )
                ),
                None => "reported cost not recorded".into(),
            },
        }
    }

    fn record_metric_value(&self, record: &ProjectUsageRecord, exact: bool) -> String {
        match self.measure {
            Measure::Tokens => match record.tokens.total {
                Some(value) => format!(
                    "{} total tokens",
                    if exact {
                        value.to_string()
                    } else {
                        compact_number(value)
                    }
                ),
                None => "total tokens not recorded".into(),
            },
            Measure::Cost => {
                let Some(currency) = self.ranking_currency() else {
                    return "currency not recorded".into();
                };
                match record.costs.iter().find(|cost| {
                    cost.currency == currency && cost.basis == accounting::CostBasis::Reported
                }) {
                    Some(cost) => {
                        format!("{} {currency} reported", format_cost(cost.nanounits, exact))
                    }
                    None => format!("{currency} reported cost not recorded"),
                }
            }
        }
    }

    fn group_cost_note(&self, group: &RankingGroup, exact: bool) -> Option<String> {
        let Some(ranking) = &self.data.project_ranking else {
            return None;
        };
        let records: Vec<_> = group
            .records
            .iter()
            .filter_map(|&index| ranking.records.get(index))
            .collect();
        let mut costs = Self::aggregate_record_costs(&records);
        if self.measure == Measure::Cost {
            let selected = self.ranking_currency();
            costs.retain(|cost| {
                !(cost.basis == accounting::CostBasis::Reported
                    && Some(cost.currency.as_str()) == selected.as_deref())
            });
        }
        self.format_cost_list(&costs, exact)
    }

    fn record_cost_note(&self, record: &ProjectUsageRecord, exact: bool) -> Option<String> {
        let mut costs = Self::aggregate_record_costs(&[record]);
        if self.measure == Measure::Cost {
            let selected = self.ranking_currency();
            costs.retain(|cost| {
                !(cost.basis == accounting::CostBasis::Reported
                    && Some(cost.currency.as_str()) == selected.as_deref())
            });
        }
        self.format_cost_list(&costs, exact)
    }

    fn ranking_group_open(&self, group: &RankingGroup) -> bool {
        match (&group.key, &self.ranking_open) {
            (Some(key), Some(RankingOpen::Project(open))) => key == open,
            (None, Some(RankingOpen::Unattributed)) => true,
            _ => false,
        }
    }

    fn draw_ranking(&self, frame: &mut Frame, area: Rect) {
        let block = panel(" Usage  ·  7 UTC days  ·  project ranking ");
        let width = usize::from(block.inner(area).width.max(1));
        let groups = self.ranking_groups();
        let complete_ranking = self.ranking_complete(&groups);
        let visible_rows = self.ranking_visible_rows();
        let mut rows = vec![Line::from(vec![
            Span::styled(
                match self.measure {
                    Measure::Tokens => "Total tokens",
                    Measure::Cost => "Reported cost",
                },
                crate::heading_style(),
            ),
            Span::styled(
                format!("  ·  {}", self.ranking_metric_label()),
                label_style(),
            ),
        ])];
        rows.extend(
            wrap_display_width(&visible_text(&self.data.scope), width)
                .into_iter()
                .map(Line::from),
        );
        rows.extend(
            wrap_display_width(&self.ranking_note(&groups), width)
                .into_iter()
                .map(|line| Line::styled(line, label_style())),
        );
        if !groups.is_empty() {
            rows.extend(
                wrap_display_width(&self.ranking_header(&groups), width)
                    .into_iter()
                    .map(|line| Line::styled(line, label_style())),
            );
            rows.push(Line::from(""));
        }
        if groups.is_empty() {
            rows.push(Line::from("No recorded project usage in this window."));
        } else {
            let mut attributed_rank = 0usize;
            for (row_index, row) in visible_rows.iter().enumerate() {
                let selected = row_index == self.ranking_cursor;
                let marker = if selected { "› " } else { "  " };
                let line = match *row {
                    RankingRow::Group(group_index) => {
                        let Some(group) = groups.get(group_index) else {
                            continue;
                        };
                        let arrow = if self.ranking_group_open(group) {
                            "▾"
                        } else {
                            "▸"
                        };
                        let prefix = if complete_ranking && group.key.is_some() {
                            attributed_rank += 1;
                            format!("{attributed_rank}. ")
                        } else {
                            String::new()
                        };
                        let label = if group.key.is_none() {
                            format!("Unattributed sessions ({})", group.records.len())
                        } else {
                            format!("{} · {} session(s)", group.label, group.records.len())
                        };
                        let mut line = format!(
                            "{marker}{arrow} {prefix}{label} · {}",
                            self.group_metric_value(group, false)
                        );
                        if let Some(note) = self.group_cost_note(group, false) {
                            line.push_str(" · ");
                            line.push_str(&note);
                        }
                        if !group.complete && group.key.is_some() {
                            line.push_str(" · reported subset");
                        }
                        line
                    }
                    RankingRow::Session { record, .. } => {
                        let Some(record) = self
                            .data
                            .project_ranking
                            .as_ref()
                            .and_then(|ranking| ranking.records.get(record))
                        else {
                            continue;
                        };
                        let label = record
                            .session_label
                            .clone()
                            .unwrap_or_else(|| "Unlabeled session".into());
                        let mut line = format!(
                            "{marker}  ↳ {label} · {}",
                            self.record_metric_value(record, false)
                        );
                        if let Some(note) = self.record_cost_note(record, false) {
                            line.push_str(" · ");
                            line.push_str(&note);
                        }
                        if record.partial {
                            line.push_str(" · reported subset");
                        }
                        line
                    }
                };
                rows.extend(
                    wrap_display_width(&line, width)
                        .into_iter()
                        .enumerate()
                        .map(|(offset, text)| {
                            if selected && offset == 0 {
                                Line::styled(text, selection_style())
                            } else {
                                Line::styled(text, theme::row(row_index))
                            }
                        }),
                );
            }
            if let Some(selection) = &self.open_session {
                rows.push(Line::from(format!(
                    "Selected session scope · {} / {} · Enter opens this exact scope",
                    selection.0, selection.1
                )));
            }
        }
        let controls = self.controls();
        rows.push(crate::components::legend(&controls, block.inner(area)));
        frame.render_widget(Paragraph::new(rows).block(block), area);
    }

    fn draw_list(&self, frame: &mut Frame, area: Rect) {
        let currency = self.currency();
        let label = self.label(currency);
        let block = panel(" Usage  ·  7 UTC days  ·  list ");
        let width = usize::from(block.inner(area).width.max(1));
        let populated = self.populated(currency);
        let cells = self.trend_cells(&populated);
        let show_trends = populated.len() >= 2;
        let mut rows = vec![
            Line::from(format!("{label} · {} · list", self.mode.label())).style(label_style()),
        ];
        if let Some(summary) = &self.data.session {
            for line in summary.lines(true) {
                rows.extend(
                    wrap_display_width(&line, width)
                        .into_iter()
                        .map(|line| Line::styled(line, label_style())),
                );
            }
        }
        if populated.is_empty() {
            rows.push(Line::from(""));
            rows.extend(
                wrap_display_width(&self.empty_reason(), width)
                    .into_iter()
                    .map(Line::from),
            );
        } else {
            let digits = cells
                .iter()
                .map(|cell| self.display(Some(cell.value)).len())
                .max()
                .unwrap_or(1)
                .max("VALUE".len());
            let header = if show_trends {
                format!("{:<10}  {:>digits$}  TREND", "DATE", "VALUE")
            } else {
                format!("{:<10}  {:>digits$}", "DATE", "VALUE")
            };
            rows.push(Line::from(header).style(label_style()));
            for cell in &cells {
                if cell.gap_before > 0 {
                    rows.push(Line::styled(
                        format!("  {}", Self::gap_text(cell.gap_before)),
                        label_style(),
                    ));
                }
                let date = format!(
                    "{}{}",
                    self.data.dates[cell.index],
                    self.partial_marker(&self.data.page.days[cell.index], cell.index)
                );
                let value = self.display(Some(cell.value));
                let line = match &cell.trend {
                    Some(trend) => format!("{date:<10}  {value:>digits$}  {trend}"),
                    None => format!("{date:<10}  {value:>digits$}"),
                };
                rows.push(Line::from(line).style(theme::row(cell.index)));
            }
            if self.has_coverage_flags(currency) {
                rows.push(Line::from(""));
                rows.extend(
                    wrap_display_width(
                        "† Today to capture time · * Retention cutoff or scan limit · ‡ Incomplete retained telemetry",
                        width,
                    )
                    .into_iter()
                    .map(Line::from),
                );
            }
        }
        let controls = self.controls();
        rows.push(crate::components::legend(&controls, block.inner(area)));
        frame.render_widget(Paragraph::new(rows).block(block), area);
    }

    fn controls(&self) -> String {
        if self.view == View::Ranking {
            let mut keys = vec!["v chart", "↑↓ select", "Enter open"];
            keys.push(match self.measure {
                Measure::Tokens => "n cost",
                Measure::Cost => "n tokens",
            });
            if self.measure == Measure::Cost && self.ranking_currencies().len() > 1 {
                keys.push("C currency");
            }
            return keys.join(" · ");
        }
        let mut keys = vec![match self.view {
            View::Chart if self.data.project_ranking.is_some() => "v list / ranking",
            View::Chart => "v list",
            View::List if self.data.project_ranking.is_some() => "v ranking",
            View::List | View::Ranking => "v chart",
        }];
        if self.available_modes().len() > 1 {
            keys.push("s source");
        }
        if self.measure == Measure::Tokens && self.available_counters().len() > 1 {
            keys.push("t counter");
        }
        keys.push(match self.measure {
            Measure::Tokens => "n cost",
            Measure::Cost => "n tokens",
        });
        if self.measure == Measure::Cost && self.currencies().len() > 1 {
            keys.push("C currency");
        }
        keys.join(" · ")
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        if matches!(self.view, View::Ranking) {
            self.draw_ranking(frame, area);
            return;
        }
        if matches!(self.view, View::List) {
            self.draw_list(frame, area);
            return;
        }
        let block = panel(" Usage  ·  7 UTC days ");
        let width = usize::from(block.inner(area).width.max(1));
        let currency = self.currency();
        let populated = self.populated(currency);
        let cells = self.trend_cells(&populated);
        let largest = populated.iter().map(|(_, value)| *value).max().unwrap_or(0);
        let digits = cells
            .iter()
            .map(|cell| self.display(Some(cell.value)).len())
            .max()
            .unwrap_or(1)
            .max(9);
        let max_bar = width.saturating_sub(digits + 22).min(56);
        let mode = self.mode.label();
        let mut rows = vec![Line::from(vec![
            Span::styled(self.label(currency), crate::heading_style()),
            Span::styled(format!("  ·  {mode}"), label_style()),
        ])];
        rows.extend(
            wrap_display_width(&visible_text(&self.data.scope), width)
                .into_iter()
                .map(Line::from),
        );
        if !self.session_lines().is_empty() {
            for line in self.session_lines() {
                rows.extend(
                    wrap_display_width(&line, width)
                        .into_iter()
                        .map(|line| Line::styled(line, label_style())),
                );
            }
        }
        if populated.is_empty() {
            rows.push(Line::from(""));
            rows.extend(
                wrap_display_width(&self.empty_reason(), width)
                    .into_iter()
                    .map(Line::from),
            );
        } else {
            if area.height >= 12 {
                rows.push(Line::from(""));
            }
            for cell in &cells {
                if cell.gap_before > 0 {
                    rows.push(Line::styled(
                        format!("  {}", Self::gap_text(cell.gap_before)),
                        label_style(),
                    ));
                }
                let day = &self.data.page.days[cell.index];
                let amount = self.display(Some(cell.value));
                let bar = if cell.value > 0 && max_bar > 0 {
                    let cells =
                        cell.value.saturating_mul(max_bar as u128).div_ceil(largest) as usize;
                    "█".repeat(cells)
                } else {
                    String::new()
                };
                let marker = self.partial_marker(day, cell.index);
                let trend = cell
                    .trend
                    .as_deref()
                    .map(|trend| format!("  {trend}"))
                    .unwrap_or_default();
                rows.push(Line::from(vec![
                    Span::styled(
                        format!("{}{} ", self.data.dates[cell.index], marker),
                        label_style(),
                    ),
                    Span::raw(format!("{amount:>digits$}{trend}  ")),
                    Span::styled(bar, theme::foreground(theme::palette().primary)),
                ]));
            }
            if self.has_coverage_flags(currency) {
                rows.push(Line::from(""));
                let coverage = match (
                    self.data.page.days.iter().any(|day| day.retention_partial),
                    self.data.page.scan_limited,
                ) {
                    (true, true) => "† Today to capture time   * Retention or scan limit",
                    (true, false) => "† Today to capture time   * Retention cutoff",
                    (false, true) => "† Today to capture time   * Scan limit",
                    (false, false) => "† Today to capture time",
                };
                rows.extend(
                    wrap_display_width(coverage, width)
                        .into_iter()
                        .map(Line::from),
                );
                if self.data.page.days.iter().any(|day| self.incomplete(day)) {
                    rows.push(Line::from("‡ Incomplete retained telemetry"));
                }
            }
        }
        let controls = self.controls();
        rows.push(crate::components::legend(&controls, block.inner(area)));
        frame.render_widget(Paragraph::new(rows).block(block), area);
    }
}

fn format_nanounits(value: u128) -> String {
    let whole = value / 1_000_000_000;
    let remainder = value % 1_000_000_000;
    if remainder != 0 {
        let fraction = format!("{remainder:09}");
        return format!("{whole}.{}", fraction.trim_end_matches('0'));
    }
    whole.to_string()
}

fn trend_label(previous: u128, current: u128) -> String {
    if current == previous {
        return "→ 0%".into();
    }
    let up = current > previous;
    if previous == 0 {
        return if up { "↑ new" } else { "↓ new" }.into();
    }
    let difference = current.abs_diff(previous);
    // Tenths of a percent: 1000 per-mille == 100.0%.
    let basis = difference.saturating_mul(1000) / previous;
    let arrow = if up { "↑ +" } else { "↓ -" };
    if basis == 0 {
        return format!("{arrow}<0.1%");
    }
    format!("{arrow}{}.{}%", basis / 10, basis % 10)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn render(terminal: &mut Terminal<TestBackend>, chart: &UsageChart) -> String {
        terminal
            .draw(|frame| chart.draw(frame, frame.area()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn page(days: impl Fn(usize) -> UsageDay) -> UsageHistoryPage {
        UsageHistoryPage {
            snapshot_id: 3.into(),
            end_unix_ns: 7,
            days: std::array::from_fn(|index| UsageDay {
                start_unix_ns: index as u64,
                ..days(index)
            }),
            retention_cutoff_unix_ns: 1,
            scan_limited: false,
        }
    }

    #[test]
    fn usage_list_omits_unreported_dates_and_shows_only_populated_rows() {
        let history = page(|index| UsageDay {
            start_unix_ns: 0,
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals {
                    reports: (index == 0 || index == 1 || index == 3)
                        .then_some(1)
                        .unwrap_or(0),
                    input_tokens: match index {
                        0 => Some("5".into()),
                        1 => Some("6".into()),
                        3 => Some("40".into()),
                        _ => None,
                    },
                    ..UsageTotals::default()
                },
                ..Default::default()
            },
            native: UsageTotals::default(),
            span: UsageTotals::default(),
            traces: Default::default(),
            logs: None,
            retention_partial: index == 0,
            scan_partial: index == 1,
        });
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut chart = UsageChart::new(UsageChartData {
                page: history.clone(),
                dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
                scope: "All authorized sources".into(),

                session: None,
                project_ranking: None,
            });
            assert!(chart.key(KeyCode::Char('v')));
            let screen = render(&mut terminal, &chart);
            for text in [
                "list",
                "DATE",
                "VALUE",
                "2026-11-04",
                "40",
                "2026-11-01",
                "2026-11-02",
            ] {
                assert!(screen.contains(text), "{width}×{height}: missing {text}");
            }
            for text in [
                "2026-11-03",
                "2026-11-05",
                "2026-11-07",
                "Unreported",
                "COVERAGE",
                "REPORTS",
            ] {
                assert!(
                    !screen.contains(text),
                    "{width}×{height}: stale {text}\n{screen}"
                );
            }
            assert!(screen.contains("TREND"));
            assert!(screen.contains("gap · no trend"));
            assert!(screen.contains("Retention cutoff") || chart.has_coverage_flags(None));
            assert!(chart.loaded_view().scope.contains("list view"));
            assert!(!chart.loaded_view().scope.contains("Snapshot"));
            let view = chart.loaded_view();
            assert_eq!(view.rows.len(), 3);
            assert!(view.rows[0].value.contains("Retention cutoff"));
            assert!(view.rows[1].value.contains("Scan limit"));
            assert!(chart.key(KeyCode::Char('n')));
            assert!(
                chart.loaded_view().rows[0]
                    .value
                    .contains("No reported cost")
            );
            assert!(chart.key(KeyCode::Char('n')));
            assert!(chart.key(KeyCode::Char('v')));
            let screen = render(&mut terminal, &chart);
            assert!(screen.contains("7 UTC days") && !screen.contains("COVERAGE"));
        }
    }

    #[test]
    fn usage_trend_requires_adjacent_comparable_reported_days_and_marks_gaps() {
        let history = page(|index| UsageDay {
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals {
                    reports: usize::from(matches!(index, 0 | 1 | 3 | 4 | 6)),
                    input_tokens: match index {
                        0 => Some("10".into()),
                        1 => Some("20".into()),
                        3 => Some("10".into()),
                        4 => Some("0".into()),
                        6 => Some("5".into()),
                        _ => None,
                    },
                    ..UsageTotals::default()
                },
                ..Default::default()
            },
            ..UsageDay {
                start_unix_ns: 0,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: Default::default(),
                retention_partial: false,
                scan_partial: false,
            }
        });
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let chart = UsageChart::new(UsageChartData {
                page: history.clone(),
                dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
                scope: "All authorized sources".into(),

                session: None,
                project_ranking: None,
            });
            let view = chart.loaded_view();
            assert_eq!(view.rows.len(), 5);
            assert!(view.rows[0].value.contains("start"));
            assert!(view.rows[1].value.contains("↑ +100.0%"));
            assert!(view.rows[2].value.contains("gap · no trend"));
            assert!(view.rows[3].value.contains("↓ -100.0%"));
            assert!(view.rows[4].value.contains("gap · no trend"));
            let text = view
                .rows
                .iter()
                .map(|row| format!("{} {}", row.label, row.value))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!text.contains("2026-11-03") && !text.contains("2026-11-06"));
            let screen = render(&mut terminal, &chart);
            assert_eq!(
                screen.matches("gap · 1 day without reported data").count(),
                2,
                "{screen}"
            );
            assert!(!screen.contains("2026-11-03"), "{screen}");
            assert!(!screen.contains("Unreported"), "{screen}");
            // Explicit zero is shown as zero; the missing day is never zero.
            assert!(view.rows[3].value.starts_with('0'));
        }

        // One reported day has no trend column and no trend wording.
        let single = page(|index| UsageDay {
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals {
                    reports: usize::from(index == 2),
                    input_tokens: (index == 2).then(|| "7".into()),
                    ..UsageTotals::default()
                },
                ..Default::default()
            },
            ..UsageDay {
                start_unix_ns: 0,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: Default::default(),
                retention_partial: false,
                scan_partial: false,
            }
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut chart = UsageChart::new(UsageChartData {
            page: single,
            dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
            scope: "All authorized sources".into(),

            session: None,
            project_ranking: None,
        });
        assert!(chart.key(KeyCode::Char('v')));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("2026-11-03") && screen.contains('7'));
        assert!(!screen.contains("TREND") && !screen.contains("trend"));
        assert!(!screen.contains("gap"));
        assert!(!screen.contains("Unreported"));
        assert_eq!(chart.loaded_view().rows.len(), 1);
    }

    #[test]
    fn usage_accounting_separates_currencies_absence_and_zero() {
        let history = page(|index| UsageDay {
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals::default(),
                costs: match index {
                    0 => vec![UsageCurrencyTotal {
                        currency: "USD".into(),
                        nanounits: "0".into(),
                        reports: 1,
                    }],
                    1 => vec![UsageCurrencyTotal {
                        currency: "USD".into(),
                        nanounits: "5".into(),
                        reports: 1,
                    }],
                    2 => vec![UsageCurrencyTotal {
                        currency: "EUR".into(),
                        nanounits: "15".into(),
                        reports: 1,
                    }],
                    _ => Vec::new(),
                },
                ..Default::default()
            },
            ..UsageDay {
                start_unix_ns: 0,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: Default::default(),
                retention_partial: false,
                scan_partial: false,
            }
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut chart = UsageChart::new(UsageChartData {
            page: history,
            dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
            scope: "All authorized sources".into(),

            session: None,
            project_ranking: None,
        });
        assert!(chart.key(KeyCode::Char('n')));
        assert!(chart.loaded_view().title.contains("EUR reported cost"));
        let view = chart.loaded_view();
        assert_eq!(view.rows.len(), 1);
        assert!(view.rows[0].value.starts_with("0.000000015"));
        assert!(view.scope.contains("reported cost only"));
        assert!(chart.key(KeyCode::Char('C')));
        assert!(chart.loaded_view().title.contains("USD reported cost"));
        let view = chart.loaded_view();
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.rows[0].label, "2026-11-01");
        assert!(view.rows[0].value.starts_with('0'));
        assert!(view.rows[1].value.starts_with("0.000000005"));
        // The day with no USD report is omitted, never shown as zero.
        assert!(!view.rows.iter().any(|row| row.label == "2026-11-04"));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("USD reported cost"), "{screen}");
        assert!(!screen.contains("EUR reported cost"), "{screen}");
        assert!(!screen.contains("Unreported"), "{screen}");
    }

    #[test]
    fn usage_accounting_tokens_never_add_cache_twice_and_skip_empty_counters() {
        let history = page(|index| UsageDay {
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: if index == 3 {
                    UsageTotals {
                        reports: 1,
                        input_tokens: Some("7".into()),
                        output_tokens: Some("3".into()),
                        cache_read_tokens: Some("2".into()),
                        cache_write_tokens: None,
                        reasoning_output_tokens: None,
                        total_tokens: Some("10".into()),
                    }
                } else {
                    UsageTotals::default()
                },
                ..Default::default()
            },
            ..UsageDay {
                start_unix_ns: 0,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: Default::default(),
                retention_partial: false,
                scan_partial: false,
            }
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut chart = UsageChart::new(UsageChartData {
            page: history,
            dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
            scope: "All authorized sources".into(),

            session: None,
            project_ranking: None,
        });
        assert_eq!(
            chart.loaded_view().rows[0].value,
            "7",
            "default counter is the first populated one"
        );
        assert!(chart.key(KeyCode::Char('t')));
        assert!(chart.loaded_view().title.contains("Output tokens"));
        assert!(chart.key(KeyCode::Char('t')));
        assert!(chart.loaded_view().title.contains("Total tokens"));
        let view = chart.loaded_view();
        assert!(view.rows[0].value.starts_with("10"));
        assert!(!view.rows[0].value.contains("12"));
        assert!(view.scope.contains("cache stays separate"));
        assert!(chart.key(KeyCode::Char('t')));
        assert!(chart.loaded_view().title.contains("Cache read tokens"));
        assert_eq!(chart.loaded_view().rows[0].value, "2");
        // Cache write and reasoning were never reported, so they are not axes.
        assert!(chart.key(KeyCode::Char('t')));
        assert!(chart.loaded_view().title.contains("Input tokens"));
        let screen = render(&mut terminal, &chart);
        assert!(!screen.contains("Cache write tokens") && !screen.contains("Unreported"));
    }

    #[test]
    fn usage_empty_window_has_one_reason_and_no_inspect_columns() {
        let history = page(|_| UsageDay {
            start_unix_ns: 0,
            combined: Default::default(),
            native: UsageTotals::default(),
            span: UsageTotals::default(),
            traces: Default::default(),
            logs: None,
            retention_partial: false,
            scan_partial: false,
        });
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut chart = UsageChart::new(UsageChartData {
                page: history.clone(),
                dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
                scope: "All authorized sources".into(),

                session: None,
                project_ranking: None,
            });
            let screen = render(&mut terminal, &chart);
            assert!(screen.contains("No input tokens reported in this 7-day window."));
            assert!(!screen.contains("Unreported"));
            assert!(!screen.contains("DATE") && !screen.contains("COVERAGE"));
            assert!(chart.key(KeyCode::Char('v')));
            let screen = render(&mut terminal, &chart);
            assert!(screen.contains("No input tokens reported"));
            assert!(!screen.contains("REPORTS") && !screen.contains("COVERAGE"));
            assert_eq!(chart.loaded_view().rows.len(), 1);
        }
    }

    #[test]
    fn usage_modes_skip_axes_without_reported_data() {
        let mut history = page(|index| UsageDay {
            start_unix_ns: 0,
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals {
                    reports: usize::from(index == 6),
                    input_tokens: (index == 6).then(|| "12".into()),
                    ..UsageTotals::default()
                },
                costs: (index == 6)
                    .then(|| UsageCurrencyTotal {
                        currency: "USD".into(),
                        nanounits: "15".into(),
                        reports: 1,
                    })
                    .into_iter()
                    .collect(),
                excluded_native_reports: 1,
                ..Default::default()
            },
            native: UsageTotals {
                reports: usize::from(index == 3),
                input_tokens: (index == 3).then(|| "32".into()),
                ..UsageTotals::default()
            },
            span: UsageTotals {
                reports: usize::from(index == 6),
                output_tokens: (index == 6).then(|| "97".into()),
                ..UsageTotals::default()
            },
            traces: if index == 6 {
                agenturm_kernel::retained_history::TraceUsageTotals {
                    traces: 2,
                    reported_error_traces: 0,
                    partial_traces: 1,
                    traces_missing_exact_cost: 1,
                    costs: vec![UsageCurrencyTotal {
                        currency: "USD".into(),
                        nanounits: "0".into(),
                        reports: 1,
                    }],
                    tokens: UsageTotals {
                        reports: 1,
                        input_tokens: Some("0".into()),
                        ..UsageTotals::default()
                    },
                    ..Default::default()
                }
            } else {
                Default::default()
            },
            logs: None,
            retention_partial: false,
            scan_partial: false,
        });
        history.days[6].logs = Some(agenturm_kernel::retained_history::ActivityLogTotals {
            logs: 3,
            reported_errors: 1,
            ..Default::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut chart = UsageChart::new(UsageChartData {
            page: history,
            dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
            scope: "All authorized sources".into(),

            session: None,
            project_ranking: None,
        });
        assert!(chart.key(KeyCode::Char('s')));
        assert!(chart.loaded_view().scope.contains("Native usage reports"));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("2026-11-04") && screen.contains("32"),
            "{screen}"
        );
        assert!(!screen.contains("2026-11-07"), "{screen}");
        assert!(chart.key(KeyCode::Char('s')));
        assert!(
            chart
                .loaded_view()
                .scope
                .contains("Span reports may overlap")
        );
        // Output is the only populated counter for span reports, so the
        // empty input/cache/total axes are skipped.
        assert!(chart.loaded_view().title.contains("Output tokens"));
        assert!(chart.key(KeyCode::Char('t')));
        assert!(chart.loaded_view().title.contains("Output tokens"));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("97"), "{screen}");
        assert!(chart.key(KeyCode::Char('s')));
        assert!(
            chart
                .loaded_view()
                .scope
                .contains("Retained trace summaries")
        );
        assert!(
            chart.loaded_view().rows[0]
                .value
                .contains("Incomplete retained telemetry")
        );
        assert!(chart.key(KeyCode::Char('s')));
        assert!(
            chart
                .loaded_view()
                .scope
                .contains("Recorded log-only activity")
        );
        assert!(chart.key(KeyCode::Char('s')));
        assert!(chart.loaded_view().scope.contains("Combined"));
    }
    fn sample_summary() -> SessionUsageSummary {
        let tokens = accounting::TokenReconciliation::from_totals(&UsageTotals {
            reports: 1,
            input_tokens: Some("12500".into()),
            output_tokens: Some("340".into()),
            cache_read_tokens: Some("800".into()),
            cache_write_tokens: None,
            reasoning_output_tokens: Some("12".into()),
            total_tokens: Some("12840".into()),
        });
        SessionUsageSummary {
            duration_ns: Some(125_000_000_000),
            duration_partial: false,
            tokens,
            costs: vec![
                accounting::CostTotal {
                    currency: "USD".into(),
                    basis: accounting::CostBasis::Reported,
                    nanounits: 15,
                    reports: 1,
                },
                accounting::CostTotal {
                    currency: "USD".into(),
                    basis: accounting::CostBasis::Estimated,
                    nanounits: 500,
                    reports: 1,
                },
                accounting::CostTotal {
                    currency: "EUR".into(),
                    basis: accounting::CostBasis::Reported,
                    nanounits: 2_500_000_000_000,
                    reports: 1,
                },
            ],
            credits_nanocredits: Some(1_250_000_000),
            partial: false,
            whole_session: true,
        }
    }

    fn usage_data_with_session(session: Option<SessionUsageSummary>) -> UsageChartData {
        let history = page(|index| UsageDay {
            start_unix_ns: 0,
            combined: agenturm_kernel::retained_history::CombinedUsageTotals {
                tokens: UsageTotals {
                    reports: usize::from(index == 6),
                    input_tokens: (index == 6).then(|| "120".into()),
                    ..UsageTotals::default()
                },
                ..Default::default()
            },
            ..UsageDay {
                start_unix_ns: 0,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: Default::default(),
                retention_partial: false,
                scan_partial: false,
            }
        });
        UsageChartData {
            page: history,
            dates: std::array::from_fn(|index| format!("2026-11-{:02}", index + 1)),
            scope: "Checkout review · Pi · whole session".into(),
            session,
            project_ranking: None,
        }
    }

    #[test]
    fn session_usage_summary_shows_duration_compact_tokens_and_separated_costs() {
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        let mut chart = UsageChart::new(usage_data_with_session(Some(sample_summary())));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("Whole session · Duration 2m 5s"),
            "{screen}"
        );
        assert!(
            screen.contains(
                "Tokens · in 12.5k · out 340 · cache read 800 (subset) · reasoning 12 · total 12.8k"
            ),
            "{screen}"
        );
        assert!(screen.contains("0.000000015 USD reported"), "{screen}");
        assert!(screen.contains("0.0000005 USD estimated"), "{screen}");
        assert!(screen.contains("2.5k EUR reported"), "{screen}");
        assert!(screen.contains("Credits · 1.25"), "{screen}");
        // Compact surface preserves small positive costs and currencies; no raw
        // zero when absent.
        assert!(!screen.contains("0 USD") && !screen.contains("0.000000000"));
        // Exact values are available on inspection in the list view.
        assert!(chart.key(KeyCode::Char('v')));
        let exact = render(&mut terminal, &chart);
        assert!(
            exact.contains("in 12500") && exact.contains("total 12840"),
            "{exact}"
        );
        assert!(exact.contains("2500 EUR reported"), "{exact}");
        let view = chart.loaded_view();
        assert!(view.rows.iter().any(|row| row.value.contains("in 12500")));
        assert!(
            view.rows
                .iter()
                .any(|row| row.value.contains("2500 EUR reported"))
        );
    }

    #[test]
    fn session_usage_summary_keeps_absent_values_absent_and_session_scope_only() {
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        let chart = UsageChart::new(usage_data_with_session(Some(SessionUsageSummary {
            partial: true,
            whole_session: true,
            ..SessionUsageSummary::default()
        })));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("Whole session · reported subset · Duration not recorded"),
            "{screen}"
        );
        assert!(screen.contains("Tokens · not recorded"), "{screen}");
        assert!(screen.contains("Cost · not recorded"), "{screen}");
        assert!(!screen.contains("0 USD") && !screen.contains("0 tokens"));
        assert!(!screen.contains("All authorized sources"));
        let view = chart.loaded_view();
        let summary: Vec<_> = view
            .rows
            .iter()
            .filter(|row| row.label == "Session summary")
            .map(|row| row.value.as_str())
            .collect();
        assert!(
            summary
                .iter()
                .any(|line| line.contains("Duration not recorded"))
        );
        assert!(
            summary
                .iter()
                .any(|line| line.contains("Cost · not recorded"))
        );
        // A non-session chart has no session summary block.
        let workspace = UsageChart::new(usage_data_with_session(None));
        let screen = render(&mut terminal, &workspace);
        assert!(!screen.contains("Whole session"));
        assert!(!screen.contains("Session summary"));
    }

    fn ranking_record(
        project: Option<&str>,
        source: &str,
        session: &str,
        label: Option<&str>,
        total: u64,
        input: u64,
        costs: Vec<(&str, accounting::CostBasis, u128)>,
        partial: bool,
    ) -> ProjectUsageRecord {
        ProjectUsageRecord {
            project: project.map(str::to_owned),
            source_id: source.into(),
            session_id: session.into(),
            session_label: label.map(str::to_owned),
            tokens: accounting::TokenReconciliation {
                reports: 1,
                input: Some(u128::from(input)),
                output: Some(u128::from(total.saturating_sub(input))),
                total: Some(u128::from(total)),
                total_source: accounting::TotalSource::Reported,
                ..accounting::TokenReconciliation::default()
            },
            costs: costs
                .into_iter()
                .map(|(currency, basis, nanounits)| accounting::CostTotal {
                    currency: currency.into(),
                    basis,
                    nanounits,
                    reports: 1,
                })
                .collect(),
            credits_nanocredits: None,
            partial,
        }
    }

    fn ranking_data(records: Vec<ProjectUsageRecord>, partial: bool) -> UsageChartData {
        let mut data = usage_data_with_session(None);
        data.scope = "All authorized sources".into();
        data.project_ranking = Some(ProjectUsageRanking {
            records,
            partial,
            period_days: USAGE_DAYS,
        });
        data
    }

    #[test]
    fn ranking_compares_complete_recorded_projects_and_opens_exact_session_scope() {
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        let data = ranking_data(
            vec![
                ranking_record(
                    Some("/work/alpha"),
                    "harness.codex",
                    "s1",
                    Some("Checkout review"),
                    40,
                    30,
                    vec![("USD", accounting::CostBasis::Reported, 500)],
                    false,
                ),
                ranking_record(
                    Some("/work/beta"),
                    "harness.pi",
                    "s2",
                    Some("Billing fix"),
                    20,
                    10,
                    vec![("USD", accounting::CostBasis::Reported, 1000)],
                    false,
                ),
            ],
            false,
        );
        let mut chart = UsageChart::new(data);
        assert!(chart.key(KeyCode::Char('v')));
        assert!(chart.key(KeyCode::Char('v')));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("project ranking"), "{screen}");
        assert!(
            screen.contains("Period · 7 UTC days · recorded projects only"),
            "{screen}"
        );
        assert!(
            screen.contains("Ranked by total tokens · 2 comparable recorded projects"),
            "{screen}"
        );
        let alpha = screen.find("alpha").unwrap();
        let beta = screen.find("beta").unwrap();
        assert!(alpha < beta, "higher total ranks first:\n{screen}");
        assert!(screen.contains("1. ") && screen.contains("2. "), "{screen}");
        assert!(
            screen.contains("alpha · 1 session(s) · 40 total tokens"),
            "{screen}"
        );
        assert!(screen.contains("0.0000005 USD reported"), "{screen}");
        let view = chart.loaded_view();
        assert_eq!(view.rows.len(), 2);
        assert!(view.title.contains("project ranking"));
        // Enter on the project row expands its exact session list.
        assert!(chart.key(KeyCode::Enter));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("Checkout review"), "{screen}");
        assert!(
            !screen.contains("Billing fix"),
            "only selected project sessions:\n{screen}"
        );
        let view = chart.loaded_view();
        assert!(view.rows.iter().any(|row| {
            row.label == "Checkout review"
                && row.value.contains("/work/alpha")
                && row.value.contains("harness.codex / s1")
        }));
        // Enter on the session row requests the exact source/session scope.
        assert!(chart.key(KeyCode::Down));
        assert!(chart.key(KeyCode::Enter));
        assert_eq!(
            chart.take_open_session(),
            Some(("harness.codex".into(), "s1".into()))
        );
        assert_eq!(chart.take_open_session(), None);
    }

    #[test]
    fn ranking_marks_partial_subset_and_never_claims_a_winner_or_allocates_unattributed() {
        let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
        let data = ranking_data(
            vec![
                ranking_record(
                    Some("/work/alpha"),
                    "harness.codex",
                    "s1",
                    Some("Alpha"),
                    40,
                    30,
                    vec![],
                    false,
                ),
                ranking_record(
                    Some("/work/beta"),
                    "harness.pi",
                    "s2",
                    Some("Beta"),
                    20,
                    10,
                    vec![],
                    false,
                ),
                ranking_record(
                    None,
                    "harness.unknown",
                    "s3",
                    Some("Unattributed work"),
                    999,
                    999,
                    vec![],
                    false,
                ),
            ],
            true,
        );
        let mut chart = UsageChart::new(data);
        assert!(chart.key(KeyCode::Char('v')));
        assert!(chart.key(KeyCode::Char('v')));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("Reported subset · ordered by total tokens · not a complete ranking"),
            "{screen}"
        );
        assert!(
            !screen.contains("1. "),
            "no winner claim on partial data:\n{screen}"
        );
        assert!(screen.contains("partial loaded page"), "{screen}");
        assert!(screen.contains("without recorded"), "{screen}");
        assert!(screen.contains("excluded"), "{screen}");
        assert!(screen.contains("Unattributed sessions (1)"), "{screen}");
        // Unattributed sessions stay separate and are not added to any project.
        let unattr = screen.find("Unattributed sessions").unwrap();
        let alpha = screen.find("alpha ·").unwrap();
        assert!(alpha < unattr);
        let view = chart.loaded_view();
        assert!(view.scope.contains("reported subset"));
        assert!(view.truncated);
    }

    #[test]
    fn ranking_separates_currencies_and_estimated_cost_and_disambiguates_project_labels() {
        let mut terminal = Terminal::new(TestBackend::new(160, 48)).unwrap();
        let data = ranking_data(
            vec![
                ranking_record(
                    Some("/one/payments"),
                    "harness.codex",
                    "a",
                    None,
                    10,
                    10,
                    vec![
                        ("USD", accounting::CostBasis::Reported, 500),
                        ("USD", accounting::CostBasis::Estimated, 9_000),
                        ("EUR", accounting::CostBasis::Reported, 700),
                    ],
                    false,
                ),
                ranking_record(
                    Some("/two/payments"),
                    "harness.pi",
                    "b",
                    None,
                    20,
                    20,
                    vec![
                        ("USD", accounting::CostBasis::Reported, 1500),
                        ("EUR", accounting::CostBasis::Reported, 200),
                    ],
                    false,
                ),
            ],
            false,
        );
        let mut chart = UsageChart::new(data);
        assert!(chart.key(KeyCode::Char('v')));
        assert!(chart.key(KeyCode::Char('v')));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("one/payments") && screen.contains("two/payments"),
            "colliding basenames stay distinct:\n{screen}"
        );
        // Cost ranking uses reported cost in the selected currency only.
        assert!(chart.key(KeyCode::Char('n')));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("reported EUR cost"), "{screen}");
        let one = screen.find("one/payments").unwrap();
        let two = screen.find("two/payments").unwrap();
        assert!(one < two, "700 EUR reported beats 200 EUR:\n{screen}");
        // Switch currency: USD reported ranks independently; estimated cost is
        // displayed separately and never added to the reported total.
        assert!(chart.key(KeyCode::Char('C')));
        let screen = render(&mut terminal, &chart);
        assert!(screen.contains("reported USD cost"), "{screen}");
        let one = screen.find("one/payments").unwrap();
        let two = screen.find("two/payments").unwrap();
        assert!(two < one, "1500 USD reported beats 500 USD:\n{screen}");
        assert!(screen.contains("0.000009 USD estimated"), "{screen}");
        assert!(!screen.contains("0.0000095"), "{screen}");
    }

    #[test]
    fn ranking_requires_at_least_two_comparable_projects() {
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        let data = ranking_data(
            vec![ranking_record(
                Some("/work/only"),
                "harness.codex",
                "s1",
                None,
                40,
                40,
                vec![],
                false,
            )],
            false,
        );
        let mut chart = UsageChart::new(data);
        assert!(chart.key(KeyCode::Char('v')));
        assert!(chart.key(KeyCode::Char('v')));
        let screen = render(&mut terminal, &chart);
        assert!(
            screen.contains("One recorded project with usage"),
            "{screen}"
        );
        assert!(screen.contains("no comparable ranking"), "{screen}");
        assert!(!screen.contains("1. "));
    }
}
