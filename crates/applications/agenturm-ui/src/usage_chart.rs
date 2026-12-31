//! Seven UTC calendar-day totals for one authorized retained history window.

use super::{
    Frame, KeyCode, LoadedView, MetricRow, Rect, label_style, panel, theme, visible_text,
    wrap_display_width,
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
                if !every_input_output {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageChartData {
    pub page: UsageHistoryPage,
    pub dates: [String; USAGE_DAYS],
    pub scope: String,
}

pub struct UsageChart {
    data: UsageChartData,
    mode: Mode,
    counter: Counter,
    measure: Measure,
    currency: usize,
    view: View,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum View {
    #[default]
    Chart,
    List,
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

impl UsageChart {
    pub fn new(data: UsageChartData) -> Self {
        let mut chart = Self {
            data,
            mode: Mode::default(),
            counter: Counter::default(),
            measure: Measure::default(),
            currency: 0,
            view: View::default(),
        };
        chart.normalize_counter();
        chart
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Char('v') => {
                self.view = match self.view {
                    View::Chart => View::List,
                    View::List => View::Chart,
                }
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
                self.currency = (self.currency + 1) % self.currencies().len().max(1);
            }
            _ => return false,
        }
        true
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

    pub(super) fn loaded_view(&self) -> LoadedView {
        let mode = self.mode.label();
        let currency = self.currency();
        let populated = self.populated(currency);
        let cells = self.trend_cells(&populated);
        let view = match self.view {
            View::Chart => "chart",
            View::List => "list",
        };
        let basis = match self.measure {
            Measure::Cost => " · reported cost only; estimated costs are not mixed in",
            Measure::Tokens if self.counter == Counter::Total => {
                " · total = reported total or input + output; cache stays separate"
            }
            Measure::Tokens => "",
        };
        if populated.is_empty() {
            return LoadedView {
                title: format!("Usage · 7 UTC days · {}", self.label(currency)),
                scope: format!("{} · {mode} · {view} view{basis}", self.data.scope),
                rows: vec![MetricRow {
                    label: "Window".into(),
                    value: self.empty_reason(),
                }],
                truncated: false,
            };
        }
        let mut truncated = false;
        let rows = cells
            .iter()
            .map(|cell| {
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
            })
            .collect();
        LoadedView {
            title: format!("Usage · 7 UTC days · {}", self.label(currency)),
            scope: format!("{} · {mode} · {view} view{basis}", self.data.scope),
            rows,
            truncated,
        }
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
        let mut keys = vec!["v chart"];
        if matches!(self.view, View::List) {
            keys[0] = "v list";
        }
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
}
