//! Snapshot-pinned usage chart loading, independent of the current feed page.

use crate::HistoryReader;
use agenturm_kernel::retained_history::UsageHistoryQuery;
use agenturm_kernel::{ExtensionId, ReadSnapshot};
use agenturm_ui::usage_chart::UsageChartData;
use std::time::{SystemTime, UNIX_EPOCH};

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
        source_id,
        session_id,
        snapshot_id: Some(snapshot_id),
        end_unix_ns,
    })?;
    let dates = std::array::from_fn(|index| utc_date(page.days[index].start_unix_ns));
    Ok(UsageChartData { page, dates, scope })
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
}
