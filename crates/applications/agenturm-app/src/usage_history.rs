//! Snapshot-pinned usage chart loading, independent of the current feed page.

use crate::HistoryReader;
use agenturm_kernel::retained_history::{
    HistoryProjection, USAGE_DAYS, UsageHistoryPage, UsageHistoryQuery, UsageTotals,
};
use agenturm_kernel::{
    ExtensionId, MAX_DURABLE_SNAPSHOT_OBSERVATIONS, Observation, ObservationKind, ObservationQuery,
    ReadSnapshot,
};
use agenturm_ui::usage_chart::accounting::{
    CostBasis, CostLedger, CostTotal, TokenReconciliation, TokenTemporality, reconcile_reports,
};
use agenturm_ui::usage_chart::{
    ProjectUsageRanking, ProjectUsageRecord, SessionUsageSummary, UsageChartData,
};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

const DAY_NS: u64 = 86_400_000_000_000;

/// Exact recorded session project association supplied by the workspace
/// roster. Sessions without an entry remain unattributed; no fallback guess.
#[allow(dead_code)] // Wired by workspace Usage load request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectAttribution {
    pub source_id: ExtensionId,
    pub session_id: String,
    pub project: String,
    pub session_label: Option<String>,
}

pub(crate) fn load(
    store: &impl HistoryReader,
    source_id: Option<ExtensionId>,
    session_id: Option<String>,
    snapshot_id: ReadSnapshot,
) -> Result<UsageChartData, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "UTC clock is unavailable")?;
    let end_unix_ns = u64::try_from(now.as_nanos()).map_err(|_| "UTC clock is out of range")?;
    let scope = match (&source_id, &session_id) {
        (Some(source), Some(session)) => format!("{}  ·  {session}", source.as_str()),
        (Some(source), None) => format!("Source {}", source.as_str()),
        _ => "All authorized sources".into(),
    };
    let page = store.query_usage_history(&UsageHistoryQuery {
        source_id: source_id.clone(),
        session_id: session_id.clone(),
        snapshot_id: Some(snapshot_id),
        end_unix_ns,
    })?;
    let dates = std::array::from_fn(|index| utc_date(page.days[index].start_unix_ns));
    let session = match (&source_id, &session_id) {
        (Some(source), Some(session)) => Some(load_session_summary(store, source, session, &page)),
        _ => None,
    };
    Ok(UsageChartData {
        page,
        dates,
        scope,
        session,
        project_ranking: None,
    })
}

/// Workspace Usage loader that also projects exact recorded project totals.
/// `attributions` must contain only sessions with an exact recorded project.
#[allow(dead_code)] // Wired by workspace Usage load request.
pub(crate) fn load_with_projects(
    store: &impl HistoryReader,
    source_id: Option<ExtensionId>,
    session_id: Option<String>,
    snapshot_id: ReadSnapshot,
    attributions: &[ProjectAttribution],
) -> Result<UsageChartData, String> {
    let mut data = load(store, source_id, session_id, snapshot_id)?;
    let ranking = load_project_ranking(store, &data.page, attributions);
    data.project_ranking = Some(ranking);
    Ok(data)
}

/// Project attributions from recorded roster sessions. Only sessions with an
/// exact recorded project path and provenance are included; missing projects
/// stay absent and conflicting session sources are not merged.
#[allow(dead_code)] // Wired by workspace Usage load request.
pub(crate) fn attributions_from_sessions(
    sessions: &[agenturm_ui::RecordedSession],
) -> Vec<ProjectAttribution> {
    sessions
        .iter()
        .filter_map(|session| {
            let project = session.project_path.as_deref()?.trim();
            session.project_origin?;
            if project.is_empty() {
                return None;
            }
            let source_id = ExtensionId::parse(session.harness_id.clone()).ok()?;
            Some(ProjectAttribution {
                source_id,
                session_id: session.session_id.clone(),
                project: project.to_owned(),
                session_label: Some(session.display_name().into_owned()),
            })
        })
        .collect()
}

#[allow(dead_code)] // Wired by workspace Usage load request.
pub(crate) fn load_workspace_with_projects(
    store: &impl HistoryReader,
    snapshot_id: ReadSnapshot,
    attributions: &[ProjectAttribution],
) -> Result<UsageChartData, String> {
    load_with_projects(store, None, None, snapshot_id, attributions)
}

#[allow(dead_code)]
fn linked_source<'a>(row: &'a Observation, target: Option<&'a str>) -> &'a str {
    target.unwrap_or_else(|| row.harness_id.as_str())
}

fn is_linked_to(row: &Observation, source: &ExtensionId) -> bool {
    if row.harness_id == *source {
        return true;
    }
    match &row.kind {
        ObservationKind::SpanTokenUsage(usage) => {
            usage.target_source_id.as_deref() == Some(source.as_str())
        }
        ObservationKind::TraceSpan(span) => {
            span.target_source_id.as_deref() == Some(source.as_str())
        }
        ObservationKind::TraceProgress(progress) => {
            progress.target_source_id.as_deref() == Some(source.as_str())
        }
        ObservationKind::OtlpActivityLog(log) => {
            log.target_source_id.as_deref() == Some(source.as_str())
        }
        _ => false,
    }
}

fn usage_totals_fields(
    input: Option<u64>,
    output: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
    total: Option<u64>,
) -> UsageTotals {
    let text = |value: Option<u64>| value.map(|value| value.to_string());
    UsageTotals {
        reports: 1,
        input_tokens: text(input),
        output_tokens: text(output),
        cache_read_tokens: text(cache_read),
        cache_write_tokens: text(cache_write),
        reasoning_output_tokens: text(reasoning),
        total_tokens: text(total),
    }
}

fn session_rows<'a>(
    rows: &'a [Observation],
    source: &ExtensionId,
    session: &str,
) -> Vec<&'a Observation> {
    rows.iter()
        .filter(|row| {
            row.identity.session_id.as_deref() == Some(session) && is_linked_to(row, source)
        })
        .collect()
}

fn session_summary_from_rows(
    rows: &[Observation],
    source: &ExtensionId,
    session: &str,
    partial: bool,
) -> SessionUsageSummary {
    let linked = session_rows(rows, source, session);
    let mut min_at = None::<u64>;
    let mut max_at = None::<u64>;
    for row in &linked {
        if row.observed_at_unix_ns == 0 {
            continue;
        }
        min_at = Some(min_at.map_or(row.observed_at_unix_ns, |v| v.min(row.observed_at_unix_ns)));
        max_at = Some(max_at.map_or(row.observed_at_unix_ns, |v| v.max(row.observed_at_unix_ns)));
    }
    let duration_ns = match (min_at, max_at) {
        (Some(min), Some(max)) if max > min => Some(max - min),
        _ => None,
    };
    let mut native = Vec::new();
    let mut span = Vec::new();
    let mut costs = CostLedger::default();
    let mut credits = None::<u128>;
    for row in &linked {
        match &row.kind {
            ObservationKind::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                total_tokens,
            } if row.harness_id == *source => native.push(usage_totals_fields(
                *input_tokens,
                *output_tokens,
                *cache_read_tokens,
                *cache_write_tokens,
                None,
                *total_tokens,
            )),
            ObservationKind::SpanTokenUsage(usage) => span.push(usage_totals_fields(
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_write_input_tokens,
                usage.reasoning_output_tokens,
                usage.total_tokens,
            )),
            ObservationKind::ReportedCost(cost) => costs.record(cost),
            ObservationKind::CreditUsage { nanocredits } => {
                *credits.get_or_insert(0) += u128::from(*nanocredits);
            }
            _ => {}
        }
    }
    let tokens = if !native.is_empty() {
        reconcile_reports(&native, TokenTemporality::Incremental)
    } else if !span.is_empty() {
        reconcile_reports(&span, TokenTemporality::Incremental)
    } else {
        TokenReconciliation::default()
    };
    SessionUsageSummary {
        duration_ns,
        duration_partial: partial && duration_ns.is_some(),
        tokens,
        costs: costs.totals(),
        credits_nanocredits: credits,
        partial,
        whole_session: true,
    }
}

fn page_token_totals(page: &UsageHistoryPage) -> TokenReconciliation {
    let mut sums = [None::<u128>; 6];
    for day in &page.days {
        let tokens = &day.combined.tokens;
        let values = [
            &tokens.input_tokens,
            &tokens.output_tokens,
            &tokens.cache_read_tokens,
            &tokens.cache_write_tokens,
            &tokens.reasoning_output_tokens,
            &tokens.total_tokens,
        ];
        for (sum, value) in sums.iter_mut().zip(values) {
            if let Some(value) = value
                .as_deref()
                .and_then(|value| value.parse::<u128>().ok())
            {
                *sum = Some(sum.unwrap_or(0).saturating_add(value));
            }
        }
    }
    let [input, output, cache_read, cache_write, reasoning, total] =
        sums.map(|value| value.map(|value| value.to_string()));
    TokenReconciliation::from_totals(&UsageTotals {
        reports: page
            .days
            .iter()
            .map(|day| day.combined.tokens.reports)
            .sum(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_output_tokens: reasoning,
        total_tokens: total,
    })
}

fn page_cost_totals(page: &UsageHistoryPage) -> Vec<CostTotal> {
    let mut totals: BTreeMap<String, (u128, usize)> = BTreeMap::new();
    for day in &page.days {
        for cost in &day.combined.costs {
            if let Ok(amount) = cost.nanounits.parse::<u128>() {
                let entry = totals.entry(cost.currency.clone()).or_default();
                entry.0 = entry.0.saturating_add(amount);
                entry.1 = entry.1.saturating_add(cost.reports);
            }
        }
    }
    totals
        .into_iter()
        .map(|(currency, (nanounits, reports))| CostTotal {
            currency,
            basis: CostBasis::Reported,
            nanounits,
            reports,
        })
        .collect()
}

fn load_session_summary(
    store: &impl HistoryReader,
    source: &ExtensionId,
    session: &str,
    page: &UsageHistoryPage,
) -> SessionUsageSummary {
    let query = ObservationQuery {
        harness_id: Some(source.as_str().to_owned()),
        session_id: Some(session.to_owned()),
        before: None,
        snapshot_id: Some(page.snapshot_id),
        limit: MAX_DURABLE_SNAPSHOT_OBSERVATIONS,
    };
    let observed = store.query_projected_history(&query, &HistoryProjection::Activity, None, None);
    if let Ok(observed) = observed {
        let partial = observed.has_more;
        let mut summary =
            session_summary_from_rows(&observed.observations, source, session, partial);
        let raw_has_usage = summary.tokens.input.is_some()
            || summary.tokens.output.is_some()
            || summary.tokens.total.is_some()
            || !summary.costs.is_empty();
        if !raw_has_usage {
            // The Activity projection can be bounded or empty for old readers;
            // fall back to the exact session usage page only for this session.
            summary.tokens = page_token_totals(page);
            summary.costs = page_cost_totals(page);
            summary.whole_session = false;
        }
        summary
    } else {
        SessionUsageSummary {
            tokens: page_token_totals(page),
            costs: page_cost_totals(page),
            whole_session: false,
            partial: true,
            ..SessionUsageSummary::default()
        }
    }
}

#[allow(dead_code)] // Wired by workspace Usage load request.
#[derive(Default)]
struct SessionAccum {
    source_id: String,
    session_id: String,
    project: Option<String>,
    session_label: Option<String>,
    native: Vec<UsageTotals>,
    span: Vec<UsageTotals>,
    costs: CostLedger,
    credits: Option<u128>,
}

#[allow(dead_code)]
fn project_ranking_from_rows(
    rows: &[Observation],
    attributions: &[ProjectAttribution],
    partial: bool,
) -> ProjectUsageRanking {
    // Exact (source, session) attribution only. Conflicting recorded project
    // claims for the same identity stay unattributed rather than guessing.
    type Attribution = (String, Option<String>);
    let mut mapping: BTreeMap<(String, String), Option<Attribution>> = BTreeMap::new();
    for attribution in attributions {
        let key = (
            attribution.source_id.as_str().to_owned(),
            attribution.session_id.clone(),
        );
        let value = Some((
            attribution.project.clone(),
            attribution.session_label.clone(),
        ));
        match mapping.get(&key) {
            Some(Some(existing)) if existing.0 != attribution.project => {
                mapping.insert(key, None);
            }
            Some(None) => {}
            _ => {
                mapping.insert(key, value);
            }
        }
    }
    let mut sessions: BTreeMap<(String, String), SessionAccum> = BTreeMap::new();
    for row in rows {
        let Some(session_id) = row.identity.session_id.clone() else {
            continue;
        };
        let (source_key, kind) = match &row.kind {
            ObservationKind::Usage { .. } => (row.harness_id.as_str().to_owned(), 0),
            ObservationKind::SpanTokenUsage(usage) => (
                linked_source(row, usage.target_source_id.as_deref()).to_owned(),
                1,
            ),
            ObservationKind::ReportedCost(_) => (row.harness_id.as_str().to_owned(), 2),
            ObservationKind::CreditUsage { .. } => (row.harness_id.as_str().to_owned(), 3),
            _ => continue,
        };
        let key = (source_key.clone(), session_id.clone());
        let accum = sessions.entry(key.clone()).or_insert_with(|| {
            let attributed = mapping.get(&key).cloned().flatten();
            let (project, session_label) = match attributed {
                Some((project, label)) => (Some(project), label),
                None => (None, None),
            };
            SessionAccum {
                source_id: source_key,
                session_id,
                project,
                session_label,
                ..SessionAccum::default()
            }
        });
        match (&row.kind, kind) {
            (
                ObservationKind::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    total_tokens,
                },
                0,
            ) => accum.native.push(usage_totals_fields(
                *input_tokens,
                *output_tokens,
                *cache_read_tokens,
                *cache_write_tokens,
                None,
                *total_tokens,
            )),
            (ObservationKind::SpanTokenUsage(usage), 1) => accum.span.push(usage_totals_fields(
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens,
                usage.cache_write_input_tokens,
                usage.reasoning_output_tokens,
                usage.total_tokens,
            )),
            (ObservationKind::ReportedCost(cost), 2) => accum.costs.record(cost),
            (ObservationKind::CreditUsage { nanocredits }, 3) => {
                *accum.credits.get_or_insert(0) += u128::from(*nanocredits);
            }
            _ => {}
        }
    }
    let records = sessions
        .into_values()
        .map(|accum| {
            let tokens = if !accum.native.is_empty() {
                reconcile_reports(&accum.native, TokenTemporality::Incremental)
            } else if !accum.span.is_empty() {
                reconcile_reports(&accum.span, TokenTemporality::Incremental)
            } else {
                TokenReconciliation::default()
            };
            ProjectUsageRecord {
                project: accum.project,
                source_id: accum.source_id,
                session_id: accum.session_id,
                session_label: accum.session_label,
                tokens,
                costs: accum.costs.totals(),
                credits_nanocredits: accum.credits,
                partial,
            }
        })
        .collect();
    ProjectUsageRanking {
        records,
        partial,
        period_days: USAGE_DAYS,
    }
}

#[allow(dead_code)]
fn load_project_ranking(
    store: &impl HistoryReader,
    page: &UsageHistoryPage,
    attributions: &[ProjectAttribution],
) -> ProjectUsageRanking {
    let query = ObservationQuery {
        harness_id: None,
        session_id: None,
        before: None,
        snapshot_id: Some(page.snapshot_id),
        limit: MAX_DURABLE_SNAPSHOT_OBSERVATIONS,
    };
    let observed =
        match store.query_projected_history(&query, &HistoryProjection::Usage, None, None) {
            Ok(observed) => observed,
            Err(_) => {
                return ProjectUsageRanking {
                    records: Vec::new(),
                    partial: true,
                    period_days: USAGE_DAYS,
                };
            }
        };
    let end = page.end_unix_ns;
    let first = end.saturating_sub((USAGE_DAYS as u64 - 1) * DAY_NS) / DAY_NS * DAY_NS;
    let partial = observed.has_more
        && observed
            .observations
            .first()
            .is_some_and(|row| row.observed_at_unix_ns >= first);
    let rows: Vec<Observation> = observed
        .observations
        .into_iter()
        .filter(|row| row.observed_at_unix_ns >= first && row.observed_at_unix_ns < end)
        .collect();
    project_ranking_from_rows(&rows, attributions, partial || page.scan_limited)
}

fn utc_date(nanos: u64) -> String {
    #[cfg(target_os = "linux")]
    if let Ok(value) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) {
        return value.date().to_string();
    }
    format!("Day {}", nanos / 86_400_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::retained_history::UsageTotals;
    use agenturm_kernel::{
        ExtensionId, NativeCostBasis, Observation, ObservationIdentity, ObservationKind,
        ReportedCost,
    };
    use agenturm_protocol::observation::NativeCostOrigin;
    use agenturm_ui::usage_chart::accounting::{
        CacheRelation, CostBasis, CostLedger, TokenReconciliation, TokenTemporality, TotalSource,
        reconcile_reports,
    };

    fn totals(
        input: Option<&str>,
        output: Option<&str>,
        cache_read: Option<&str>,
        cache_write: Option<&str>,
        total: Option<&str>,
    ) -> UsageTotals {
        UsageTotals {
            reports: 1,
            input_tokens: input.map(str::to_owned),
            output_tokens: output.map(str::to_owned),
            cache_read_tokens: cache_read.map(str::to_owned),
            cache_write_tokens: cache_write.map(str::to_owned),
            reasoning_output_tokens: None,
            total_tokens: total.map(str::to_owned),
        }
    }

    fn cost_observation(
        currency: &str,
        nanounits: u64,
        basis: Option<NativeCostBasis>,
    ) -> Observation {
        Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: format!("cost-{currency}-{nanounits}-{}", basis.is_some()),
            revision: 0,
            identity: ObservationIdentity::session("session-a"),
            observed_at_unix_ns: 1,
            kind: ObservationKind::ReportedCost(ReportedCost {
                currency: currency.into(),
                nanounits,
                span: None,
                native_origin: basis.map(|basis| NativeCostOrigin {
                    basis,
                    rounded: false,
                }),
            }),
        }
    }

    #[test]
    fn accounting_reconciles_reported_total_and_cache_subset_without_double_count() {
        // Codex reports input that already contains cached input:
        // input 7 + output 3 = reported total 10; cache read 2 is a subset.
        let codex = totals(Some("7"), Some("3"), Some("2"), Some("1"), Some("10"));
        let reconciled = TokenReconciliation::from_totals(&codex);
        assert_eq!(reconciled.total, Some(10));
        assert_eq!(reconciled.total_source, TotalSource::Reported);
        assert_eq!(reconciled.cache_relation, CacheRelation::SubsetOfInput);
        assert_eq!(reconciled.uncached_input, Some(5));
        assert_eq!(reconciled.cache_read, Some(2));
        assert_eq!(reconciled.cache_write, Some(1));
        assert_ne!(reconciled.total, Some(13), "cache must not be added twice");

        // Without a reported total, only input + output are derived; cache
        // remains a separately displayed subset and is never inferred into it.
        let missing_total = totals(Some("7"), Some("3"), Some("2"), None, None);
        let derived = TokenReconciliation::from_totals(&missing_total);
        assert_eq!(derived.total, Some(10));
        assert_eq!(derived.total_source, TotalSource::DerivedInputOutput);
        assert_eq!(derived.cache_relation, CacheRelation::Unknown);
        assert_eq!(derived.uncached_input, None);

        // A producer that includes cache in its own total is honoured as
        // stated, and the overlapping counters stay separate.
        let separate = totals(Some("7"), Some("3"), Some("2"), Some("1"), Some("13"));
        let explicit = TokenReconciliation::from_totals(&separate);
        assert_eq!(explicit.total, Some(13));
        assert_eq!(explicit.cache_relation, CacheRelation::IncludedSeparately);

        // An inconsistent reported total stays authoritative instead of being
        // silently rewritten; overlap is unknown.
        let inconsistent = totals(Some("7"), Some("3"), Some("2"), None, Some("11"));
        let unknown = TokenReconciliation::from_totals(&inconsistent);
        assert_eq!(unknown.total, Some(11));
        assert_eq!(unknown.cache_relation, CacheRelation::Unknown);

        // Absent counters are missing, not zero.
        let absent = TokenReconciliation::from_totals(&UsageTotals::default());
        assert_eq!(absent.total, None);
        assert_eq!(absent.total_source, TotalSource::Unreported);
        let zero =
            TokenReconciliation::from_totals(&totals(Some("0"), Some("0"), None, None, Some("0")));
        assert_eq!(zero.total, Some(0));
        assert_eq!(zero.total_source, TotalSource::Reported);
    }

    #[test]
    fn accounting_keeps_reported_estimated_and_absent_cost_in_separate_currencies() {
        let rows = [
            cost_observation("USD", 0, None),
            cost_observation("USD", 500, Some(NativeCostBasis::Estimate)),
            cost_observation("USD", 700, Some(NativeCostBasis::ProviderReported)),
            cost_observation("EUR", 8, Some(NativeCostBasis::Estimate)),
            cost_observation("JPY", 9, Some(NativeCostBasis::Unknown)),
        ];
        let refs: Vec<&Observation> = rows.iter().collect();
        let ledger = CostLedger::from_observations(&refs);
        assert_eq!(ledger.amount("USD", CostBasis::Reported), Some(700));
        assert_eq!(ledger.amount("USD", CostBasis::Estimated), Some(500));
        assert_eq!(ledger.amount("USD", CostBasis::Unknown), None);
        assert_eq!(ledger.amount("EUR", CostBasis::Estimated), Some(8));
        assert_eq!(ledger.amount("EUR", CostBasis::Reported), None);
        assert_eq!(ledger.amount("JPY", CostBasis::Unknown), Some(9));
        // A currency with no cost report is absent, never zero.
        assert_eq!(ledger.amount("GBP", CostBasis::Reported), None);
        let totals = ledger.totals();
        assert_eq!(totals.len(), 4);
        assert!(totals.iter().all(|total| total.currency != "GBP"));
        let usd_reported = totals
            .iter()
            .find(|total| total.currency == "USD" && total.basis == CostBasis::Reported)
            .unwrap();
        assert_eq!(usd_reported.reports, 2);
        // Zero from an explicit report differs from no report.
        let zero_only = [cost_observation("USD", 0, None)];
        let refs: Vec<&Observation> = zero_only.iter().collect();
        let ledger = CostLedger::from_observations(&refs);
        assert_eq!(ledger.amount("USD", CostBasis::Reported), Some(0));
        assert_eq!(ledger.amount("EUR", CostBasis::Reported), None);
    }

    #[test]
    fn accounting_reconciles_cumulative_versus_incremental_token_reports() {
        let snapshots = [
            totals(Some("4"), Some("2"), None, None, Some("6")),
            totals(Some("10"), Some("5"), None, None, Some("15")),
        ];
        let cumulative = reconcile_reports(&snapshots, TokenTemporality::Cumulative);
        assert_eq!(
            cumulative.total,
            Some(15),
            "cumulative snapshots are not summed"
        );
        assert_eq!(cumulative.input, Some(10));
        assert_eq!(cumulative.output, Some(5));
        assert_eq!(cumulative.reports, 1);
        let incremental = reconcile_reports(&snapshots, TokenTemporality::Incremental);
        assert_eq!(incremental.total, Some(21), "incremental reports sum once");
        assert_eq!(incremental.input, Some(14));
        assert_eq!(incremental.output, Some(7));
        assert_eq!(incremental.reports, 2);
        // A partial sum of totals is not presented as a total.
        let partial = [
            totals(Some("4"), Some("2"), None, None, Some("6")),
            totals(Some("10"), Some("5"), None, None, None),
        ];
        let reconciled = reconcile_reports(&partial, TokenTemporality::Incremental);
        assert_eq!(
            reconciled.total,
            Some(21),
            "complete input/output derive the sum"
        );
        assert_eq!(reconciled.total_source, TotalSource::DerivedInputOutput);
        let incomplete = [
            totals(Some("4"), Some("2"), None, None, Some("6")),
            totals(Some("10"), None, None, None, None),
        ];
        let reconciled = reconcile_reports(&incomplete, TokenTemporality::Incremental);
        assert_eq!(reconciled.total, None);
    }
    fn usage_observation(
        source: &str,
        session: &str,
        at: u64,
        input: Option<u64>,
        output: Option<u64>,
        cache_read: Option<u64>,
        total: Option<u64>,
    ) -> Observation {
        Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: format!("usage-{session}-{at}"),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: at,
            kind: ObservationKind::Usage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_write_tokens: None,
                total_tokens: total,
            },
        }
    }

    fn session_cost_observation(
        source: &str,
        session: &str,
        at: u64,
        currency: &str,
        nanounits: u64,
        basis: Option<NativeCostBasis>,
    ) -> Observation {
        let mut row = cost_observation(currency, nanounits, basis);
        row.harness_id = ExtensionId::parse(source).unwrap();
        let operation = format!("cost-{session}-{at}");
        row.event_id = format!("{operation}:cost");
        row.identity = ObservationIdentity::session(session);
        row.identity.operation_id = Some(operation);
        row.observed_at_unix_ns = at;
        row
    }

    fn span_observation(
        source: &str,
        target: Option<&str>,
        session: &str,
        at: u64,
        input: Option<u64>,
        total: Option<u64>,
    ) -> Observation {
        use agenturm_kernel::{SpanTokenUsage, TraceSpanIdentity};
        Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: format!("span-usage-{session}-{at}"),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: at,
            kind: ObservationKind::SpanTokenUsage(SpanTokenUsage {
                span: TraceSpanIdentity {
                    trace_id: "1".repeat(32),
                    span_id: format!("{:016}", at),
                },
                target_source_id: target.map(str::to_owned),
                input_tokens: input,
                output_tokens: None,
                cache_read_input_tokens: None,
                cache_write_input_tokens: None,
                reasoning_output_tokens: None,
                total_tokens: total,
            }),
        }
    }

    #[test]
    fn session_summary_uses_only_exact_session_rows_and_keeps_cost_basis_separate() {
        let source = ExtensionId::parse("harness.fixture").unwrap();
        let rows = vec![
            usage_observation(
                "harness.fixture",
                "s1",
                1_000,
                Some(10),
                Some(5),
                Some(2),
                Some(15),
            ),
            session_cost_observation(
                "harness.fixture",
                "s1",
                1_500,
                "USD",
                500,
                Some(NativeCostBasis::Estimate),
            ),
            session_cost_observation(
                "harness.fixture",
                "s1",
                2_000,
                "USD",
                700,
                Some(NativeCostBasis::ProviderReported),
            ),
            session_cost_observation(
                "harness.fixture",
                "s1",
                2_500,
                "EUR",
                8,
                Some(NativeCostBasis::Estimate),
            ),
            // Other sessions and same-ID sessions from other sources must not
            // contribute to this session's summary.
            usage_observation("harness.fixture", "s2", 3_000, Some(999), None, None, None),
            usage_observation("harness.other", "s1", 3_500, Some(888), None, None, None),
            session_cost_observation("harness.other", "s1", 3_600, "USD", 9_999, None),
        ];
        let summary = session_summary_from_rows(&rows, &source, "s1", false);
        assert_eq!(summary.duration_ns, Some(1_500));
        assert!(!summary.duration_partial);
        assert_eq!(summary.tokens.input, Some(10));
        assert_eq!(summary.tokens.output, Some(5));
        assert_eq!(summary.tokens.cache_read, Some(2));
        assert_eq!(summary.tokens.total, Some(15));
        assert_eq!(summary.costs.len(), 3);
        assert_eq!(summary.costs[0].currency, "EUR");
        assert_eq!(summary.costs[0].basis, CostBasis::Estimated);
        assert_eq!(summary.costs[0].nanounits, 8);
        assert_eq!(summary.costs[1].currency, "USD");
        assert_eq!(summary.costs[1].basis, CostBasis::Reported);
        assert_eq!(summary.costs[1].nanounits, 700);
        assert_eq!(summary.costs[2].currency, "USD");
        assert_eq!(summary.costs[2].basis, CostBasis::Estimated);
        assert_eq!(summary.costs[2].nanounits, 500);
        assert!(summary.costs.iter().all(|cost| cost.nanounits != 9_999));
        assert!(summary.whole_session && !summary.partial);

        let partial = session_summary_from_rows(&rows, &source, "s1", true);
        assert!(partial.partial);
        assert!(partial.duration_partial);
    }

    #[test]
    fn session_summary_page_fallback_keeps_currency_totals_and_absence() {
        let page = UsageHistoryPage {
            snapshot_id: 4.into(),
            end_unix_ns: 10 * DAY_NS + 5,
            days: std::array::from_fn(|index| agenturm_kernel::retained_history::UsageDay {
                start_unix_ns: index as u64 * DAY_NS,
                native: UsageTotals::default(),
                span: UsageTotals::default(),
                traces: Default::default(),
                logs: None,
                combined: if index == 6 {
                    agenturm_kernel::retained_history::CombinedUsageTotals {
                        tokens: UsageTotals {
                            reports: 1,
                            input_tokens: Some("7".into()),
                            output_tokens: Some("3".into()),
                            total_tokens: Some("10".into()),
                            ..UsageTotals::default()
                        },
                        costs: vec![agenturm_kernel::retained_history::UsageCurrencyTotal {
                            currency: "EUR".into(),
                            nanounits: "15".into(),
                            reports: 1,
                        }],
                        ..Default::default()
                    }
                } else {
                    Default::default()
                },
                retention_partial: false,
                scan_partial: false,
            }),
            retention_cutoff_unix_ns: 0,
            scan_limited: false,
        };
        let tokens = page_token_totals(&page);
        assert_eq!(tokens.input, Some(7));
        assert_eq!(tokens.output, Some(3));
        assert_eq!(tokens.total, Some(10));
        assert_eq!(tokens.total_source, TotalSource::Reported);
        let costs = page_cost_totals(&page);
        assert_eq!(costs.len(), 1);
        assert_eq!(costs[0].currency, "EUR");
        assert_eq!(costs[0].basis, CostBasis::Reported);
        assert_eq!(costs[0].nanounits, 15);
        // Absent currencies stay absent.
        assert!(costs.iter().all(|cost| cost.currency != "USD"));
    }

    #[test]
    fn ranking_projects_require_exact_source_session_attribution_and_preserve_basis() {
        let source_a = ExtensionId::parse("harness.a").unwrap();
        let rows = vec![
            usage_observation(
                "harness.a",
                "same",
                10,
                Some(10),
                Some(5),
                Some(2),
                Some(15),
            ),
            session_cost_observation(
                "harness.a",
                "same",
                11,
                "USD",
                500,
                Some(NativeCostBasis::Estimate),
            ),
            // Same session ID on another source is not the attributed session.
            usage_observation("harness.b", "same", 12, Some(100), None, None, Some(100)),
            usage_observation("harness.a", "second", 13, Some(7), None, None, Some(7)),
            span_observation(
                "otlp.fixture",
                Some("harness.a"),
                "third",
                14,
                Some(20),
                Some(20),
            ),
            usage_observation("harness.a", "conflict", 15, Some(3), None, None, Some(3)),
        ];
        let attributions = vec![
            ProjectAttribution {
                source_id: source_a.clone(),
                session_id: "same".into(),
                project: "/work/alpha".into(),
                session_label: Some("Checkout review".into()),
            },
            ProjectAttribution {
                source_id: source_a.clone(),
                session_id: "second".into(),
                project: "/work/beta".into(),
                session_label: None,
            },
            ProjectAttribution {
                source_id: source_a.clone(),
                session_id: "third".into(),
                project: "/work/beta".into(),
                session_label: Some("Span session".into()),
            },
            // Conflicting recorded project claims stay unattributed.
            ProjectAttribution {
                source_id: source_a.clone(),
                session_id: "conflict".into(),
                project: "/work/alpha".into(),
                session_label: None,
            },
            ProjectAttribution {
                source_id: source_a.clone(),
                session_id: "conflict".into(),
                project: "/work/beta".into(),
                session_label: None,
            },
        ];
        let ranking = project_ranking_from_rows(&rows, &attributions, false);
        assert_eq!(ranking.records.len(), 5);
        let find = |source: &str, session: &str| {
            ranking
                .records
                .iter()
                .find(|record| record.source_id == source && record.session_id == session)
                .unwrap()
        };
        let alpha = find("harness.a", "same");
        assert_eq!(alpha.project.as_deref(), Some("/work/alpha"));
        assert_eq!(alpha.session_label.as_deref(), Some("Checkout review"));
        assert_eq!(alpha.tokens.total, Some(15));
        assert_eq!(alpha.costs.len(), 1);
        assert_eq!(alpha.costs[0].basis, CostBasis::Estimated);
        assert_eq!(alpha.costs[0].nanounits, 500);
        // Same session ID on source B was never guessed into project A.
        let other = find("harness.b", "same");
        assert_eq!(other.project, None);
        assert_eq!(other.tokens.total, Some(100));
        let beta = find("harness.a", "second");
        assert_eq!(beta.project.as_deref(), Some("/work/beta"));
        // Span usage attributed through an exact target source and session.
        let span = find("harness.a", "third");
        assert_eq!(span.project.as_deref(), Some("/work/beta"));
        assert_eq!(span.tokens.total, Some(20));
        assert_eq!(find("harness.a", "conflict").project, None);
        // Estimated cost is never converted to reported cost or a guessed price.
        let reported = ranking
            .records
            .iter()
            .flat_map(|record| record.costs.iter())
            .filter(|cost| cost.basis == CostBasis::Reported)
            .count();
        assert_eq!(reported, 0);
        let partial = project_ranking_from_rows(&rows, &attributions, true);
        assert!(partial.partial);
        assert!(partial.records.iter().all(|record| record.partial));
    }

    #[test]
    fn session_summary_and_workspace_ranking_query_the_pinned_store_exactly() {
        use agenturm_kernel::ObservationStore;
        use agenturm_store::Store;
        let mut store = Store::open(":memory:").unwrap();
        let now = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        )
        .unwrap();
        let at_early = now - 5_000_000_000;
        let at_late = now - 1_000_000_000;
        let source_a = ExtensionId::parse("harness.a").unwrap();
        let usage = usage_observation(
            "harness.a",
            "s1",
            at_early,
            Some(10),
            Some(5),
            Some(2),
            Some(15),
        );
        let cost = session_cost_observation(
            "harness.a",
            "s1",
            at_late,
            "USD",
            500,
            Some(NativeCostBasis::Estimate),
        );
        let mut message = cost.clone();
        message.event_id = cost.identity.operation_id.clone().unwrap();
        message.kind = ObservationKind::Message {
            role: "assistant".into(),
        };
        message.identity.operation_id = None;
        ObservationStore::commit(&mut store, "harness.a", None, "a", &[usage, message, cost])
            .unwrap();
        ObservationStore::commit(
            &mut store,
            "harness.b",
            None,
            "b",
            &[usage_observation(
                "harness.b",
                "s1",
                at_early,
                Some(100),
                None,
                None,
                Some(100),
            )],
        )
        .unwrap();

        let page = store
            .query_usage_history(
                &UsageHistoryQuery {
                    source_id: Some(source_a.clone()),
                    session_id: Some("s1".into()),
                    snapshot_id: None,
                    end_unix_ns: now,
                },
                None,
            )
            .unwrap();
        let summary = load_session_summary(&store, &source_a, "s1", &page);
        assert_eq!(summary.duration_ns, Some(4_000_000_000));
        assert_eq!(summary.tokens.total, Some(15));
        assert_eq!(summary.costs.len(), 1);
        assert_eq!(summary.costs[0].basis, CostBasis::Estimated);
        assert_eq!(summary.costs[0].nanounits, 500);
        assert!(summary.whole_session);

        let workspace_page = store
            .query_usage_history(
                &UsageHistoryQuery {
                    source_id: None,
                    session_id: None,
                    snapshot_id: None,
                    end_unix_ns: now,
                },
                None,
            )
            .unwrap();
        let attributions = [ProjectAttribution {
            source_id: source_a,
            session_id: "s1".into(),
            project: "/work/alpha".into(),
            session_label: Some("Checkout review".into()),
        }];
        let data = load_workspace_with_projects(&store, workspace_page.snapshot_id, &attributions)
            .unwrap();
        let ranking = data.project_ranking.expect("project ranking");
        assert_eq!(ranking.records.len(), 2);
        let alpha = ranking
            .records
            .iter()
            .find(|record| record.source_id == "harness.a")
            .unwrap();
        assert_eq!(alpha.project.as_deref(), Some("/work/alpha"));
        assert_eq!(alpha.session_label.as_deref(), Some("Checkout review"));
        assert_eq!(alpha.tokens.total, Some(15));
        assert_eq!(alpha.costs[0].basis, CostBasis::Estimated);
        // Same session ID on source B stays unattributed; no guessed project.
        let other = ranking
            .records
            .iter()
            .find(|record| record.source_id == "harness.b")
            .unwrap();
        assert_eq!(other.project, None);
        assert_eq!(other.tokens.total, Some(100));
    }
}
