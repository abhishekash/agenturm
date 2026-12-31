//! Initial metric catalog source for the terminal browser.

use crate::HistoryReader;
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::retained_history::{MetricHistoryPage, MetricHistoryQuery};

pub(crate) fn initial(
    store: &impl HistoryReader,
    snapshot_id: ReadSnapshot,
) -> Result<MetricHistoryPage, String> {
    store.query_metric_history(&MetricHistoryQuery::Series {
        source_id: None,
        snapshot_id: Some(snapshot_id),
        after: None,
        search: None,
        limit: agenturm_ui::metric_history::METRIC_PAGE_SIZE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ReadSnapshot;
    use agenturm_kernel::retained_history::MetricHistoryPage;

    #[test]
    fn metric_history_initial_catalog_reads_bounded_series_for_the_pinned_snapshot() {
        let store = agenturm_store::Store::open(":memory:").unwrap();
        let page = initial(&store, ReadSnapshot::new(0, None)).unwrap();
        let MetricHistoryPage::Series { rows, next, .. } = page else {
            panic!("initial metric history must be a series catalog page");
        };
        assert!(rows.is_empty());
        assert!(next.is_none());
        assert!(agenturm_ui::metric_history::METRIC_PAGE_SIZE > 0);
        assert!(
            agenturm_ui::metric_history::METRIC_PAGE_SIZE
                <= agenturm_kernel::retained_history::MAX_METRIC_HISTORY_PAGE
        );
    }
}
