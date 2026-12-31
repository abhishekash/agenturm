//! Async retained metric navigation and the pinned Usage chart.

use super::*;
use crate::metric_history::{MetricBrowser, MetricInput};
use crate::usage_chart::UsageChart;
use agenturm_kernel::retained_history::MetricHistoryPage;

pub(super) enum HistoryAnalytics {
    Metrics(Box<MetricBrowser>),
    Usage(Box<UsageChart>),
}

impl HistoryAnalytics {
    pub(super) fn take(selection: &HistorySelection, page: &mut HistoryPage) -> Option<Self> {
        let snapshot = page.snapshot.history_snapshot_id;
        match selection {
            HistorySelection::All(WorkspaceView::Metrics)
            | HistorySelection::Session(_, SessionView::Metrics) => {
                let series = page.features.metric_history.take()?;
                if !matches!(series.as_ref(), MetricHistoryPage::Series { snapshot_id, .. } if *snapshot_id == snapshot)
                {
                    return None;
                }
                MetricBrowser::new(*series).map(|browser| Self::Metrics(Box::new(browser)))
            }
            HistorySelection::All(WorkspaceView::Usage)
            | HistorySelection::Session(_, SessionView::Usage) => {
                let data = page.features.usage_history.take()?;
                (data.page.snapshot_id == snapshot)
                    .then(|| Self::Usage(Box::new(UsageChart::new(*data))))
            }
            _ => None,
        }
    }

    pub(super) fn loaded_view(&self) -> LoadedView {
        match self {
            Self::Metrics(browser) => browser.loaded_view(),
            Self::Usage(chart) => chart.loaded_view(),
        }
    }

    pub(super) fn help(&self) -> &'static str {
        match self {
            Self::Metrics(_) => concat!(
                "/ Search retained catalog · d Series details\n",
                "↑/↓ Select or scroll · Home/End First / last · Enter Open selected row\n",
                "[ / ] Previous / next retained page\n",
                "e Next exemplar · Enter Open exact trace span\n",
                "B Capability metrics · R Refresh snapshot\n",
                "c Copy · x Export · Esc Back · q Quit",
            ),
            Self::Usage(_) => concat!(
                "v Chart / list exact values / project ranking (when recorded projects exist)\n",
                "s Source mode (only modes with reported data)\n",
                "t Token counter (only populated counters)\n",
                "n Tokens / reported cost · C Currency (when mixed)\n",
                "Ranking: ↑↓ select · Enter open project / exact session scope\n",
                "B Usage evidence · R Refresh snapshot\n",
                "c Copy · x Export · Esc Back · q Quit",
            ),
        }
    }

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        pending: bool,
        message: Option<&str>,
    ) {
        match self {
            Self::Metrics(browser) => browser.draw_in(frame, area, pending, message),
            Self::Usage(chart) => {
                let [body, footer] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(area);
                chart.draw(frame, body);
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::from("B evidence · c copy · x export · Esc back · q quit")
                            .style(label_style()),
                        Line::from(message.map_or_else(
                            || {
                                if pending {
                                    "Loading retained history…".into()
                                } else {
                                    String::new()
                                }
                            },
                            visible_text,
                        )),
                    ]),
                    footer,
                );
            }
        }
    }
}

impl Workspace {
    pub(super) fn finish_metric_read(&mut self, result: Result<WorkspaceResponse, String>) {
        let Some(HistoryAnalytics::Metrics(browser)) = self
            .history
            .last_mut()
            .and_then(HistoryView::active_analytics_mut)
        else {
            return;
        };
        match result {
            Ok(WorkspaceResponse::MetricHistory(page)) => {
                self.message = if browser.apply(page) {
                    None
                } else {
                    Some("Metric history response did not match the pinned selection".into())
                };
            }
            result => {
                browser.cancel_read();
                self.message = match result {
                    Err(error) => Some(error),
                    Ok(_) => Some("History reader returned an unexpected metric response".into()),
                };
            }
        }
    }

    pub(super) fn handle_metric_input(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        input: MetricInput,
        cancel: bool,
    ) -> bool {
        match input {
            MetricInput::Read(query) => {
                self.request(
                    sender,
                    WorkspaceRequest::MetricHistory(query),
                    Change::MetricHistory { cancelled: false },
                );
                if self.pending.is_none()
                    && let Some(HistoryAnalytics::Metrics(browser)) = self
                        .history
                        .last_mut()
                        .and_then(HistoryView::active_analytics_mut)
                {
                    browser.cancel_read();
                }
                true
            }
            MetricInput::Back | MetricInput::Handled => {
                if cancel && matches!(input, MetricInput::Back) {
                    self.history.pop();
                }
                self.message = None;
                true
            }
            MetricInput::Unhandled => false,
        }
    }

    /// These views own local navigation while sharing the global request slot.
    pub(super) fn analytics_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
        code: KeyCode,
    ) -> bool {
        let Some(view) = self.history.last_mut() else {
            return false;
        };
        if view.analytics.is_some() && code == KeyCode::Char('B') {
            if self.pending.is_none() {
                view.show_evidence = !view.show_evidence;
                self.message = None;
            }
            return true;
        }
        let cancel = keymap::back(key) || code == KeyCode::Esc;
        let Some(analytics) = view.active_analytics_mut() else {
            return false;
        };
        if matches!(
            key.code,
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
        ) && !cancel
        {
            return true;
        }
        match analytics {
            HistoryAnalytics::Usage(chart) => {
                if chart.key(code) {
                    self.message = None;
                    if let Some((source_id, session_id)) = chart.take_open_session() {
                        let session = self.agents.catalog.as_ref().and_then(|catalog| {
                            catalog
                                .sessions
                                .iter()
                                .find(|session| {
                                    session.harness_id == source_id
                                        && session.session_id == session_id
                                })
                                .cloned()
                        });
                        if let Some(session) = session {
                            self.close_prompts();
                            self.cancel_foreground_read();
                            self.open(
                                sender,
                                HistorySelection::Session(session, SessionView::Usage),
                            );
                        } else {
                            self.message = Some(
                                "Selected session is not on the loaded roster page · reopen Agents to load it"
                                    .into(),
                            );
                        }
                    }
                    return true;
                }
            }
            HistoryAnalytics::Metrics(browser) => {
                if cancel {
                    match &mut self.pending {
                        Some(Change::MetricHistory { cancelled }) if !*cancelled => {
                            *cancelled = true;
                            browser.cancel_read();
                            self.message = None;
                            return true;
                        }
                        None | Some(Change::MetricHistory { .. }) => {}
                        Some(_) => return true,
                    }
                }
                let code = if cancel { KeyCode::Esc } else { code };
                let input = browser.key(code, self.pending.is_some());
                return self.handle_metric_input(sender, input, cancel);
            }
        }
        false
    }
}

/// Trace latency and prioritization rules shared with the app's trace pane
/// producers. Overlapping child spans are never summed; a missing parent stays
/// unlinked instead of disappearing or being attached to a guessed parent.
#[allow(dead_code)] // Wired to the app trace pane producer through the central request.
pub(super) mod traces {
    use agenturm_kernel::TraceStatus;

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct SpanTiming {
        pub span_id: String,
        pub parent_id: Option<String>,
        pub started_at_unix_ns: u64,
        pub finished_at_unix_ns: u64,
        pub status: TraceStatus,
    }

    impl SpanTiming {
        pub(super) fn duration_ns(&self) -> u64 {
            self.finished_at_unix_ns
                .saturating_sub(self.started_at_unix_ns)
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct TraceTiming {
        pub has_error: bool,
        pub duration_ns: u64,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum Placement {
        Root,
        Child { parent_index: usize, depth: usize },
        Unlinked,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(super) struct TreeRow {
        pub index: usize,
        pub placement: Placement,
        pub duration_ns: u64,
        pub status: TraceStatus,
    }

    /// Wall-clock duration of the whole trace: earliest start to latest finish.
    /// Overlapping children do not extend the range and are never added.
    pub(super) fn trace_duration_ns(spans: &[SpanTiming]) -> Option<u64> {
        let first = spans.first()?;
        let mut start = first.started_at_unix_ns;
        let mut end = first.finished_at_unix_ns;
        for span in spans.iter().skip(1) {
            start = start.min(span.started_at_unix_ns);
            end = end.max(span.finished_at_unix_ns);
        }
        Some(end.saturating_sub(start))
    }

    /// Order whole traces for the list: errors first, then slowest duration,
    /// then original stable order. No identity values are used as labels.
    pub(super) fn order_traces(traces: &[TraceTiming]) -> Vec<usize> {
        let mut order: Vec<usize> = (0..traces.len()).collect();
        order.sort_by(|&left, &right| {
            let left = &traces[left];
            let right = &traces[right];
            right
                .has_error
                .cmp(&left.has_error)
                .then_with(|| right.duration_ns.cmp(&left.duration_ns))
        });
        order
    }

    fn child_order(spans: &[SpanTiming], children: &[Vec<usize>]) -> Vec<usize> {
        let mut ordered = children.to_vec();
        for group in &mut ordered {
            group.sort_by(|&left, &right| {
                let left_span = &spans[left];
                let right_span = &spans[right];
                let left_error = left_span.status == TraceStatus::Error;
                let right_error = right_span.status == TraceStatus::Error;
                right_error
                    .cmp(&left_error)
                    .then_with(|| right_span.duration_ns().cmp(&left_span.duration_ns()))
                    .then_with(|| left.cmp(&right))
            });
        }
        ordered.into_iter().flatten().collect()
    }

    /// Build an execution tree with error and slow children first. Spans whose
    /// parent is missing from the page are labelled unlinked, never summed into
    /// a synthetic root. Cycles are broken deterministically and remain visible.
    pub(super) fn execution_tree(spans: &[SpanTiming]) -> Vec<TreeRow> {
        use std::collections::HashMap;
        let mut by_id = HashMap::with_capacity(spans.len());
        for (index, span) in spans.iter().enumerate() {
            by_id.entry(span.span_id.as_str()).or_insert(index);
        }
        let mut children = vec![Vec::new(); spans.len()];
        let mut roots = Vec::new();
        let mut unlinked = Vec::new();
        for (index, span) in spans.iter().enumerate() {
            match span.parent_id.as_deref() {
                None => roots.push(index),
                Some(parent) => match by_id.get(parent).copied() {
                    Some(parent_index) if parent_index != index => {
                        children[parent_index].push(index)
                    }
                    _ => unlinked.push(index),
                },
            }
        }
        // Prioritize errors and slow spans among roots too.
        let ordered_flat = child_order(spans, &children);
        let mut ordered_children: Vec<Vec<usize>> = vec![Vec::new(); spans.len()];
        for index in ordered_flat {
            for parent in 0..spans.len() {
                if children[parent].contains(&index) {
                    ordered_children[parent].push(index);
                }
            }
        }
        roots.sort_by(|&left, &right| {
            let left_error = spans[left].status == TraceStatus::Error;
            let right_error = spans[right].status == TraceStatus::Error;
            right_error
                .cmp(&left_error)
                .then_with(|| spans[right].duration_ns().cmp(&spans[left].duration_ns()))
                .then_with(|| left.cmp(&right))
        });
        let mut visited = vec![false; spans.len()];
        let mut rows = Vec::with_capacity(spans.len());
        let mut queue: Vec<(usize, Placement)> = roots
            .into_iter()
            .rev()
            .map(|index| (index, Placement::Root))
            .collect();
        while let Some((index, placement)) = queue.pop() {
            if visited[index] {
                continue;
            }
            visited[index] = true;
            rows.push(TreeRow {
                index,
                placement,
                duration_ns: spans[index].duration_ns(),
                status: spans[index].status,
            });
            let depth = match placement {
                Placement::Child { depth, .. } => depth.saturating_add(1),
                _ => 1,
            };
            for &child in ordered_children[index].iter().rev() {
                queue.push((
                    child,
                    Placement::Child {
                        parent_index: index,
                        depth,
                    },
                ));
            }
        }
        for index in unlinked {
            if visited[index] {
                continue;
            }
            let mut pending = vec![(index, Placement::Unlinked)];
            while let Some((current, placement)) = pending.pop() {
                if visited[current] {
                    continue;
                }
                visited[current] = true;
                rows.push(TreeRow {
                    index: current,
                    placement,
                    duration_ns: spans[current].duration_ns(),
                    status: spans[current].status,
                });
                let depth = match placement {
                    Placement::Child { depth, .. } => depth.saturating_add(1),
                    _ => 1,
                };
                for &child in ordered_children[current].iter().rev() {
                    pending.push((
                        child,
                        Placement::Child {
                            parent_index: current,
                            depth,
                        },
                    ));
                }
            }
        }
        // Parent cycles not reached from roots or unlinked roots remain visible.
        for index in 0..spans.len() {
            if visited[index] {
                continue;
            }
            rows.push(TreeRow {
                index,
                placement: Placement::Unlinked,
                duration_ns: spans[index].duration_ns(),
                status: spans[index].status,
            });
            visited[index] = true;
        }
        rows
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn span(
            id: &str,
            parent: Option<&str>,
            start: u64,
            finish: u64,
            status: TraceStatus,
        ) -> SpanTiming {
            SpanTiming {
                span_id: id.into(),
                parent_id: parent.map(str::to_owned),
                started_at_unix_ns: start,
                finished_at_unix_ns: finish,
                status,
            }
        }

        #[test]
        fn traces_overlapping_children_are_never_summed() {
            let spans = vec![
                span("root", None, 0, 100_000_000, TraceStatus::Ok),
                span("a", Some("root"), 20_000_000, 80_000_000, TraceStatus::Ok),
                span("b", Some("root"), 30_000_000, 60_000_000, TraceStatus::Ok),
            ];
            assert_eq!(trace_duration_ns(&spans), Some(100_000_000));
            assert_ne!(trace_duration_ns(&spans), Some(190_000_000));
            assert_eq!(trace_duration_ns(&[]), None);
        }

        #[test]
        fn traces_missing_parent_remains_unlinked_not_dropped_or_attached() {
            let spans = vec![
                span("root", None, 0, 10, TraceStatus::Ok),
                span("orphan", Some("missing-parent"), 1, 5, TraceStatus::Error),
            ];
            let tree = execution_tree(&spans);
            assert_eq!(tree.len(), 2);
            assert_eq!(tree[0].placement, Placement::Root);
            assert_eq!(tree[1].placement, Placement::Unlinked);
            assert_eq!(tree[1].status, TraceStatus::Error);
            assert!(matches!(tree[1].placement, Placement::Unlinked));
        }

        #[test]
        fn traces_prioritize_errors_then_slow_duration_and_children() {
            let traces = [
                TraceTiming {
                    has_error: false,
                    duration_ns: 900,
                },
                TraceTiming {
                    has_error: true,
                    duration_ns: 100,
                },
                TraceTiming {
                    has_error: false,
                    duration_ns: 200,
                },
                TraceTiming {
                    has_error: true,
                    duration_ns: 400,
                },
            ];
            assert_eq!(order_traces(&traces), vec![3, 1, 0, 2]);
            let spans = vec![
                span("root", None, 0, 100, TraceStatus::Ok),
                span("fast-ok", Some("root"), 0, 5, TraceStatus::Ok),
                span("slow-ok", Some("root"), 0, 80, TraceStatus::Ok),
                span("fast-error", Some("root"), 0, 1, TraceStatus::Error),
            ];
            let tree = execution_tree(&spans);
            let children: Vec<_> = tree
                .iter()
                .filter(|row| matches!(row.placement, Placement::Child { .. }))
                .map(|row| spans[row.index].span_id.as_str())
                .collect();
            assert_eq!(children, ["fast-error", "slow-ok", "fast-ok"]);
        }

        #[test]
        fn traces_cycle_spans_remain_visible_once_without_looping() {
            let spans = vec![
                span("a", Some("b"), 0, 5, TraceStatus::Ok),
                span("b", Some("a"), 1, 4, TraceStatus::Ok),
            ];
            let tree = execution_tree(&spans);
            assert_eq!(tree.len(), 2);
            assert_eq!(tree[0].index, 0);
            assert_eq!(tree[1].index, 1);
        }
    }
}
