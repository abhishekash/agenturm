//! Snapshot-pinned metric catalog, chronological points, and explicit exemplars.

use super::pane_filter::{Filter, FilterKey};
use super::{
    Frame, KeyCode, Layout, LoadedView, MetricRow, Rect, label_style, panel, selection_style,
    theme, visible_text, wrap_display_width,
};
use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::metric::{
    ExponentialBuckets, MetricData, MetricKind, MetricPoint, MetricSeries, MetricTemporality,
};
use agenturm_kernel::retained_history::{
    MAX_METRIC_SEARCH_BYTES, MetricExemplarTrace, MetricHistoryPage, MetricHistoryQuery,
    MetricLatestValue, MetricPointEntry, MetricPointPosition, MetricSeriesEntry, MetricSeriesKey,
    MetricSeriesPosition,
};
use ratatui::layout::Constraint;
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use std::collections::VecDeque;
use std::fmt::Display;

pub const METRIC_PAGE_SIZE: usize = 32;
const BACK_PAGES: usize = 4;

pub enum MetricInput {
    Read(Box<MetricHistoryQuery>),
    Back,
    Handled,
    Unhandled,
}

struct Page<Row, Position> {
    rows: Vec<Row>,
    next: Option<Position>,
    selection: ListState,
}

impl<Row, Position> Page<Row, Position> {
    fn new(rows: Vec<Row>, next: Option<Position>) -> Self {
        let selection = ListState::default().with_selected((!rows.is_empty()).then_some(0));
        Self {
            rows,
            next,
            selection,
        }
    }

    fn selected(&self) -> Option<&Row> {
        self.rows.get(self.selection.selected()?)
    }

    fn move_selection(&mut self, delta: isize) {
        if let Some(index) = self.selection.selected() {
            self.selection.select(Some(
                index.saturating_add_signed(delta).min(self.rows.len() - 1),
            ));
        }
    }

    fn select_edge(&mut self, first: bool) {
        if !self.rows.is_empty() {
            self.selection
                .select(Some(if first { 0 } else { self.rows.len() - 1 }));
        }
    }
}

struct Pages<Row, Position> {
    current: Page<Row, Position>,
    previous: VecDeque<Page<Row, Position>>,
}

impl<Row, Position> Pages<Row, Position> {
    fn new(rows: Vec<Row>, next: Option<Position>) -> Self {
        Self {
            current: Page::new(rows, next),
            previous: VecDeque::new(),
        }
    }

    fn advance(&mut self, rows: Vec<Row>, next: Option<Position>) {
        let old = std::mem::replace(&mut self.current, Page::new(rows, next));
        if self.previous.len() == BACK_PAGES {
            self.previous.pop_front();
        }
        self.previous.push_back(old);
    }

    fn back(&mut self) {
        if let Some(previous) = self.previous.pop_back() {
            self.current = previous;
        }
    }

    fn paging_hint(&self) -> &'static str {
        match (self.previous.is_empty(), self.current.next.is_some()) {
            (true, true) => "   ] next page",
            (false, true) => "   [ previous   ] next",
            (false, false) => "   [ previous page",
            (true, false) => "",
        }
    }
}

struct PointHistory {
    series: MetricSeriesKey,
    series_meta: MetricSeries,
    pages: Pages<MetricPointEntry, MetricPointPosition>,
}

#[derive(Default)]
struct PointDetail {
    exemplar: usize,
    scroll: Scroll,
}

#[derive(Default)]
struct Scroll {
    offset: u16,
    max_offset: u16,
}

impl Scroll {
    fn key(&mut self, key: KeyCode) -> bool {
        let delta = match key {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -8,
            KeyCode::PageDown => 8,
            KeyCode::Home => {
                self.offset = 0;
                return true;
            }
            KeyCode::End => {
                self.offset = self.max_offset;
                return true;
            }
            _ => return false,
        };
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(self.max_offset);
        true
    }
}

struct TraceDetail {
    evidence: Option<Box<MetricExemplarTrace>>,
    scroll: Scroll,
}

enum PendingRead {
    SeriesPage,
    Search(String),
    OpenSeries(MetricSeriesEntry),
    PointPage(MetricSeriesKey),
    Exemplar(MetricPointPosition, usize),
}

pub struct MetricBrowser {
    snapshot_id: ReadSnapshot,
    source_id: Option<agenturm_kernel::ExtensionId>,
    catalog: Pages<MetricSeriesEntry, MetricSeriesPosition>,
    filter: Filter,
    series_detail: Option<Scroll>,
    history: Option<PointHistory>,
    detail: Option<PointDetail>,
    trace: Option<TraceDetail>,
    pending: Option<PendingRead>,
}

impl MetricBrowser {
    pub fn new(page: MetricHistoryPage) -> Option<Self> {
        Self::scoped(page, None)
    }

    pub fn scoped(
        page: MetricHistoryPage,
        source_id: Option<agenturm_kernel::ExtensionId>,
    ) -> Option<Self> {
        let MetricHistoryPage::Series {
            snapshot_id,
            rows,
            next,
        } = page
        else {
            return None;
        };
        let browser = Self {
            snapshot_id,
            source_id,
            catalog: Pages::new(rows, next),
            filter: Filter::default(),
            series_detail: None,
            history: None,
            detail: None,
            trace: None,
            pending: None,
        };
        browser
            .matches_series(
                snapshot_id,
                &browser.catalog.current.rows,
                browser.catalog.current.next.as_ref(),
                None,
            )
            .then_some(browser)
    }

    pub fn cancel_read(&mut self) {
        self.pending = None;
    }

    pub fn apply(&mut self, page: MetricHistoryPage) -> bool {
        let Some(request) = self.pending.take() else {
            return false;
        };
        match (request, page) {
            (
                PendingRead::SeriesPage,
                MetricHistoryPage::Series {
                    snapshot_id,
                    rows,
                    next,
                },
            ) if self.matches_series(snapshot_id, &rows, next.as_ref(), self.search()) => {
                self.catalog.advance(rows, next);
            }
            (
                PendingRead::Search(query),
                MetricHistoryPage::Series {
                    snapshot_id,
                    rows,
                    next,
                },
            ) if self.matches_series(snapshot_id, &rows, next.as_ref(), nonempty(&query)) => {
                let selected = self
                    .catalog
                    .current
                    .selected()
                    .and_then(|prior| rows.iter().position(|row| row.key == prior.key));
                self.catalog = Pages::new(rows, next);
                if let Some(selected) = selected {
                    self.catalog.current.selection.select(Some(selected));
                }
                self.filter = Filter::with_query(query);
            }
            (
                PendingRead::OpenSeries(entry),
                MetricHistoryPage::Points {
                    snapshot_id,
                    rows,
                    next,
                },
            ) if self.matches_points(
                &entry.key,
                &entry.series,
                snapshot_id,
                &rows,
                next.as_ref(),
            ) =>
            {
                self.history = Some(PointHistory {
                    series: entry.key,
                    series_meta: entry.series,
                    pages: Pages::new(rows, next),
                });
            }
            (
                PendingRead::PointPage(series),
                MetricHistoryPage::Points {
                    snapshot_id,
                    rows,
                    next,
                },
            ) if self.matches_points(
                &series,
                &self.point_series_meta(&series),
                snapshot_id,
                &rows,
                next.as_ref(),
            ) =>
            {
                let Some(history) = &mut self.history else {
                    return false;
                };
                history.pages.advance(rows, next);
            }
            (PendingRead::Exemplar(point, index), MetricHistoryPage::Exemplar { trace }) => {
                let Some(current) = self.point() else {
                    return false;
                };
                let Some(exemplar) = current.point.exemplars.get(index) else {
                    return false;
                };
                if current.position != point
                    || self
                        .detail
                        .as_ref()
                        .is_none_or(|detail| detail.exemplar != index)
                    || trace.as_ref().is_some_and(|trace| {
                        trace.snapshot_id != self.snapshot_id
                            || trace.source_id != point.series.source_id
                            || exemplar.trace_id.as_deref() != Some(trace.span.trace_id.as_str())
                            || exemplar.span_id.as_deref() != Some(trace.span.span_id.as_str())
                    })
                {
                    return false;
                }
                self.trace = Some(TraceDetail {
                    evidence: trace,
                    scroll: Scroll::default(),
                });
            }
            _ => return false,
        }
        true
    }

    fn matches_series(
        &self,
        snapshot: ReadSnapshot,
        rows: &[MetricSeriesEntry],
        next: Option<&MetricSeriesPosition>,
        search: Option<&str>,
    ) -> bool {
        let matches_scope = |key: &MetricSeriesKey| {
            self.source_id
                .as_ref()
                .is_none_or(|source| key.source_id == *source)
        };
        snapshot == self.snapshot_id
            && rows.len() <= METRIC_PAGE_SIZE
            && rows
                .iter()
                .all(|row| row.key.series_id == row.series.id && matches_scope(&row.key))
            && next.is_none_or(|cursor| {
                cursor.snapshot_id == snapshot
                    && cursor.search.as_deref() == search
                    && cursor.source_filter == self.source_id
                    && rows.last().is_some_and(|row| row.key == cursor.series)
            })
    }

    fn search(&self) -> Option<&str> {
        nonempty(self.filter.query())
    }

    fn series_query(
        &self,
        search: Option<String>,
        after: Option<MetricSeriesPosition>,
    ) -> MetricHistoryQuery {
        MetricHistoryQuery::Series {
            source_id: self.source_id.clone(),
            snapshot_id: Some(self.snapshot_id),
            search,
            after,
            limit: METRIC_PAGE_SIZE,
        }
    }

    fn point_series_meta(&self, series: &MetricSeriesKey) -> MetricSeries {
        self.history
            .as_ref()
            .filter(|history| history.series == *series)
            .map(|history| history.series_meta.clone())
            .unwrap_or_else(|| MetricSeries {
                id: series.series_id.clone(),
                name: String::new(),
                unit: String::new(),
                service: None,
                scope: None,
                kind: agenturm_kernel::metric::MetricKind::Gauge,
                temporality: agenturm_kernel::metric::MetricTemporality::Unspecified,
                monotonic: None,
            })
    }

    fn matches_points(
        &self,
        series: &MetricSeriesKey,
        series_meta: &MetricSeries,
        snapshot: ReadSnapshot,
        rows: &[MetricPointEntry],
        next: Option<&MetricPointPosition>,
    ) -> bool {
        let matches = |point: &MetricPointPosition| {
            point.series == *series && point.snapshot_id == self.snapshot_id
        };
        // A points page belongs to one exact series with one unit. Mixing
        // inconsistent units or series metadata is rejected rather than shown
        // as one continuous measurement.
        snapshot == self.snapshot_id
            && rows.iter().all(|row| {
                matches(&row.position)
                    && (series_meta.name.is_empty()
                        || (row.point.series == *series_meta
                            && row.point.series.unit == series_meta.unit))
            })
            && next.is_none_or(matches)
    }

    fn point(&self) -> Option<&MetricPointEntry> {
        self.history.as_ref()?.pages.current.selected()
    }

    pub(super) fn editing_filter(&self) -> bool {
        self.filter.editing()
    }

    pub(super) fn filter_key(&mut self, key: KeyCode, loading: bool) -> MetricInput {
        if self.history.is_some()
            || self.series_detail.is_some()
            || loading
            || self.pending.is_some()
        {
            return MetricInput::Unhandled;
        }
        let previous = self.filter.query().to_owned();
        match self.filter.key_with_limit(key, MAX_METRIC_SEARCH_BYTES) {
            FilterKey::Changed => {
                let query = self.filter.query().to_owned();
                self.filter = Filter::with_query(previous);
                let read = self.series_query(nonempty(&query).map(str::to_owned), None);
                self.read(PendingRead::Search(query), read)
            }
            FilterKey::Handled => MetricInput::Handled,
            FilterKey::Ignored => MetricInput::Unhandled,
        }
    }

    pub fn key(&mut self, key: KeyCode, loading: bool) -> MetricInput {
        match self.filter_key(key, loading) {
            MetricInput::Unhandled => {}
            input => return input,
        }
        if key == KeyCode::Esc {
            if self.trace.take().is_some()
                || self.detail.take().is_some()
                || self.history.take().is_some()
                || self.series_detail.take().is_some()
            {
                self.cancel_read();
                return MetricInput::Handled;
            }
            self.cancel_read();
            return MetricInput::Back;
        }
        if let Some(trace) = &mut self.trace {
            return if trace.scroll.key(key) {
                MetricInput::Handled
            } else {
                MetricInput::Unhandled
            };
        }
        if loading || self.pending.is_some() {
            return match key {
                KeyCode::Enter
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Char('j' | 'k' | 'd' | 'e' | '[' | ']') => MetricInput::Handled,
                _ => MetricInput::Unhandled,
            };
        }
        if self.detail.is_some() {
            return self.detail_key(key);
        }
        if self.history.is_none()
            && let Some(detail) = &mut self.series_detail
        {
            if detail.key(key) {
                return MetricInput::Handled;
            }
            if key != KeyCode::Enter {
                return MetricInput::Unhandled;
            }
        }
        if matches!(key, KeyCode::Home | KeyCode::End) {
            if let Some(history) = &mut self.history {
                history.pages.current.select_edge(key == KeyCode::Home);
            } else {
                self.catalog.current.select_edge(key == KeyCode::Home);
            }
            return MetricInput::Handled;
        }
        let delta = match key {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -8,
            KeyCode::PageDown => 8,
            _ => 0,
        };
        if delta != 0 {
            if let Some(history) = &mut self.history {
                history.pages.current.move_selection(delta);
            } else {
                self.catalog.current.move_selection(delta);
            }
            return MetricInput::Handled;
        }
        let request = if let Some(history) = &mut self.history {
            match key {
                KeyCode::Enter => {
                    if history.pages.current.selected().is_some() {
                        self.detail = Some(PointDetail::default());
                    }
                    return MetricInput::Handled;
                }
                KeyCode::Char('[') => {
                    history.pages.back();
                    return MetricInput::Handled;
                }
                KeyCode::Char(']') => history.pages.current.next.clone().map(|before| {
                    (
                        PendingRead::PointPage(history.series.clone()),
                        MetricHistoryQuery::Points {
                            series: history.series.clone(),
                            snapshot_id: self.snapshot_id,
                            before: Some(before),
                            limit: METRIC_PAGE_SIZE,
                        },
                    )
                }),
                _ => return MetricInput::Unhandled,
            }
        } else {
            match key {
                KeyCode::Enter => self.catalog.current.selected().map(|row| {
                    (
                        PendingRead::OpenSeries(row.clone()),
                        MetricHistoryQuery::Points {
                            series: row.key.clone(),
                            snapshot_id: self.snapshot_id,
                            before: None,
                            limit: METRIC_PAGE_SIZE,
                        },
                    )
                }),
                KeyCode::Char('[') => {
                    self.catalog.back();
                    return MetricInput::Handled;
                }
                KeyCode::Char('d') => {
                    if self.catalog.current.selected().is_some() {
                        self.series_detail = Some(Scroll::default());
                    }
                    return MetricInput::Handled;
                }
                KeyCode::Char(']') => self.catalog.current.next.clone().map(|after| {
                    (
                        PendingRead::SeriesPage,
                        self.series_query(self.search().map(str::to_owned), Some(after)),
                    )
                }),
                _ => return MetricInput::Unhandled,
            }
        };
        match request {
            Some((pending, query)) => self.read(pending, query),
            None => MetricInput::Handled,
        }
    }

    fn detail_key(&mut self, key: KeyCode) -> MetricInput {
        let Some(point) = self.point() else {
            return MetricInput::Unhandled;
        };
        let count = point.point.exemplars.len();
        let detail = self.detail.as_mut().expect("open metric point");
        if detail.scroll.key(key) {
            return MetricInput::Handled;
        }
        match key {
            KeyCode::Char('e') if count > 0 => {
                detail.exemplar = (detail.exemplar + 1) % count;
                detail.scroll.offset = 0;
            }
            KeyCode::Enter if count > 0 => {
                let index = detail.exemplar;
                let point = self.point().expect("open metric point");
                let exemplar = &point.point.exemplars[index];
                if exemplar.trace_id.is_none() || exemplar.span_id.is_none() {
                    self.trace = Some(TraceDetail {
                        evidence: None,
                        scroll: Scroll::default(),
                    });
                    return MetricInput::Handled;
                }
                let position = point.position.clone();
                return self.read(
                    PendingRead::Exemplar(position.clone(), index),
                    MetricHistoryQuery::Exemplar {
                        point: position,
                        exemplar_index: index,
                    },
                );
            }
            KeyCode::Char('e') | KeyCode::Enter => {}
            _ => return MetricInput::Unhandled,
        }
        MetricInput::Handled
    }

    fn read(&mut self, pending: PendingRead, query: MetricHistoryQuery) -> MetricInput {
        self.pending = Some(pending);
        MetricInput::Read(Box::new(query))
    }

    pub(super) fn loaded_view(&self) -> LoadedView {
        let snapshot = format!(
            "Retained metric metadata{} · Snapshot {}",
            self.source_id.as_ref().map_or_else(String::new, |source| {
                format!(" · Source {}", source.as_str())
            }),
            self.snapshot_id
        );
        if let Some(trace) = &self.trace {
            let scope = self.point().map_or(snapshot.clone(), |row| {
                format!(
                    "{} / {} / {}",
                    row.position.series.source_id.as_str(),
                    row.position.event_id,
                    snapshot
                )
            });
            return LoadedView {
                title: "Metric exemplar trace".into(),
                scope,
                rows: detail_rows(trace_lines(trace.evidence.as_deref())),
                truncated: false,
            };
        }
        if let Some(detail) = &self.detail
            && let Some(point) = self.point()
        {
            return LoadedView {
                title: "Metric point".into(),
                scope: format!(
                    "{} · {snapshot}",
                    series_scope(&point.point.series, &point.position.series.source_id)
                ),
                rows: detail_rows(point_lines(point, detail.exemplar, true)),
                truncated: point.point.exemplars.len() > 1,
            };
        }
        if let Some(history) = &self.history {
            let rows = history
                .pages
                .current
                .rows
                .iter()
                .map(|row| MetricRow {
                    label: timestamp(row.position.observed_at_unix_ns),
                    value: point_summary(&row.point),
                })
                .collect();
            return LoadedView {
                title: "Metric points".into(),
                scope: format!(
                    "{} · {snapshot}",
                    series_scope(&history.series_meta, &history.series.source_id)
                ),
                rows,
                truncated: !history.pages.previous.is_empty()
                    || history.pages.current.next.is_some(),
            };
        }
        if self.series_detail.is_some()
            && let Some(row) = self.catalog.current.selected()
        {
            return LoadedView {
                title: "Metric series details".into(),
                scope: format!(
                    "{} · {snapshot}",
                    series_scope(&row.series, &row.key.source_id)
                ),
                rows: detail_rows(series_lines(row)),
                truncated: false,
            };
        }
        LoadedView {
            title: "Metrics · OTLP series".into(),
            scope: match self.search() {
                Some(query) => format!("{snapshot} · Catalog search {query}"),
                None => snapshot,
            },
            rows: self
                .catalog
                .current
                .rows
                .iter()
                .map(|row| MetricRow {
                    label: visible_text(&row.series.name),
                    value: catalog_row_value(row, self.source_id.is_none()),
                })
                .collect(),
            truncated: !self.catalog.previous.is_empty() || self.catalog.current.next.is_some(),
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, pending: bool, status: Option<&str>) {
        self.draw_in(frame, frame.area(), pending, status);
    }

    pub(crate) fn draw_in(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        pending: bool,
        status: Option<&str>,
    ) {
        let [body, footer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(area);
        let hint = self.hint();
        let status = status.map(visible_text);
        let scope_status = if self.source_id.is_some() {
            "Selected metric source · pinned history"
        } else {
            "All authorized metric sources · pinned history"
        };
        frame.render_widget(
            Paragraph::new(vec![
                crate::components::legend(&hint, footer),
                Line::from(status.unwrap_or_else(|| {
                    if pending || self.pending.is_some() {
                        "Reading pinned metric history…"
                    } else {
                        scope_status
                    }
                    .into()
                })),
                crate::components::legend("B evidence · c copy · x export · q quit", footer),
            ]),
            footer,
        );
        if let Some(trace) = &mut self.trace {
            let lines = trace_lines(trace.evidence.as_deref());
            render_lines(
                frame,
                body,
                " Exemplar trace ",
                lines,
                Some(&mut trace.scroll),
            );
        } else if let (Some(detail), Some(point)) = (&self.detail, self.point()) {
            let lines = point_lines(point, detail.exemplar, true);
            render_lines(
                frame,
                body,
                " Metric point ",
                lines,
                self.detail.as_mut().map(|detail| &mut detail.scroll),
            );
        } else if let Some(history) = &mut self.history {
            let (list, preview) = split(frame, body);
            let page = &mut history.pages.current;
            let items = page.rows.iter().map(|row| {
                ListItem::new(format!(
                    "{}   {}",
                    timestamp(row.position.observed_at_unix_ns),
                    point_summary(&row.point),
                ))
            });
            if page.rows.is_empty() {
                render_lines(
                    frame,
                    list,
                    " Metric points ",
                    vec!["No retained points for this series.".into()],
                    None,
                );
            } else {
                let heading = format!(
                    " Metric points · {} · newest first ",
                    visible_text(&history.series_meta.name)
                );
                frame.render_stateful_widget(
                    List::new(items)
                        .block(panel(heading.as_str()))
                        .highlight_symbol("›  ")
                        .highlight_style(selection_style()),
                    list,
                    &mut page.selection,
                );
            }
            if let Some(area) = preview {
                let rows = page
                    .selected()
                    .map_or_else(Vec::new, |row| point_lines(row, 0, false));
                render_lines(frame, area, " Selected point ", rows, None);
            }
        } else if self.series_detail.is_some() {
            let rows = self
                .catalog
                .current
                .selected()
                .map_or_else(Vec::new, series_lines);
            render_lines(
                frame,
                body,
                " Metric series details ",
                rows,
                self.series_detail.as_mut(),
            );
        } else {
            let query = if let Some(PendingRead::Search(needle)) = &self.pending {
                Some(Line::styled(
                    format!("Search catalog · {} …", visible_text(needle)),
                    label_style(),
                ))
            } else {
                self.filter.field("Search catalog:", body.width)
            };
            let body = if let Some(label) = query {
                let [query, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
                frame.render_widget(Paragraph::new(label), query);
                rest
            } else {
                body
            };
            let (list, preview) = split(frame, body);
            let title = if self.source_id.is_some() {
                " OTLP series · Selected metric source "
            } else {
                " OTLP series · All authorized metric sources "
            };
            let multiple_sources = self.source_id.is_none();
            let page = &mut self.catalog.current;
            let items = page.rows.iter().map(|row| {
                ListItem::new(Line::from(vec![
                    Span::raw(visible_text(&row.series.name)),
                    Span::styled(
                        format!("  {}", catalog_row_value(row, multiple_sources)),
                        label_style(),
                    ),
                ]))
            });
            if page.rows.is_empty() {
                let empty = if self.filter.active() {
                    "No matching retained metric series."
                } else {
                    "No retained OTLP metric series."
                };
                render_lines(frame, list, title, vec![empty.into()], None);
            } else {
                frame.render_stateful_widget(
                    List::new(items)
                        .block(panel(title))
                        .highlight_symbol("›  ")
                        .highlight_style(selection_style()),
                    list,
                    &mut page.selection,
                );
            }
            if let Some(area) = preview {
                let rows = page.selected().map_or_else(Vec::new, series_lines);
                render_lines(frame, area, " Selected series ", rows, None);
            }
        }
    }

    fn hint(&self) -> String {
        if let Some(keys) = self.filter.keys() {
            return keys.into();
        }
        if self.trace.is_some() {
            "Esc point   ↑↓ scroll".into()
        } else if self.detail.is_some() {
            let extras = if self
                .point()
                .is_some_and(|row| !row.point.exemplars.is_empty())
            {
                "   e next exemplar   Enter trace"
            } else {
                ""
            };
            format!("Esc points   ↑↓ scroll{extras}")
        } else if let Some(history) = &self.history {
            format!(
                "Esc series   ↑↓ select   Home/End   Enter details{}",
                history.pages.paging_hint()
            )
        } else if self.series_detail.is_some() {
            "Esc catalog   ↑↓ scroll   Enter points".into()
        } else {
            format!(
                "/ search   d details   Enter points   ↑↓ Home/End{}",
                self.catalog.paging_hint()
            )
        }
    }
}

fn nonempty(query: &str) -> Option<&str> {
    (!query.is_empty()).then_some(query)
}

fn detail_rows(lines: Vec<String>) -> Vec<MetricRow> {
    lines
        .into_iter()
        .map(|line| {
            let (label, value) = line
                .trim()
                .split_once(' ')
                .map_or(("Detail", line.trim()), |(label, value)| (label, value));
            MetricRow {
                label: label.into(),
                value: value.into(),
            }
        })
        .collect()
}

fn trace_lines(trace: Option<&MetricExemplarTrace>) -> Vec<String> {
    match trace {
        Some(trace) => vec![
            format!("Trace {}", trace.span.trace_id),
            format!("Span {}", trace.span.span_id),
            format!("Source {}", trace.source_id.as_str()),
            format!("Session {}", trace.session_id),
            format!("Turn {}", present(trace.turn_id.as_deref())),
            format!("Worker {}", present(trace.worker_id.as_deref())),
            format!("Started {}", timestamp(trace.span.started_at_unix_ns)),
            format!("Status {:?}", trace.span.status),
        ],
        None => vec![
            "No exact retained trace span for this exemplar.".into(),
            "Both IDs must match a span in the same source and snapshot.".into(),
        ],
    }
}

fn split(frame: &mut Frame, area: Rect) -> (Rect, Option<Rect>) {
    if area.width >= 100 {
        let [list, preview] = crate::components::columns(frame, area, Constraint::Percentage(54));
        (list, Some(preview))
    } else {
        (area, None)
    }
}

fn render_lines(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<String>,
    detail: Option<&mut Scroll>,
) {
    let block = panel(title);
    let inner = block.inner(area);
    let rows = lines
        .iter()
        .flat_map(|line| wrap_display_width(line, usize::from(inner.width.max(1))))
        .enumerate()
        .map(|(index, line)| Line::from(line).style(theme::row(index)))
        .collect::<Vec<_>>();
    let scroll = detail.map_or(0, |detail| {
        detail.max_offset = rows.len().saturating_sub(usize::from(inner.height)) as u16;
        detail.offset = detail.offset.min(detail.max_offset);
        detail.offset
    });
    frame.render_widget(Paragraph::new(rows).block(block).scroll((scroll, 0)), area);
}

fn timestamp(nanos: u64) -> String {
    let Ok(at) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) else {
        return "Time unavailable".into();
    };
    let fraction = format!(".{:09}", at.nanosecond());
    format!(
        "{} {:02}:{:02}:{:02}{} UTC",
        at.date(),
        at.hour(),
        at.minute(),
        at.second(),
        fraction.trim_end_matches('0').trim_end_matches('.')
    )
}

fn present<T: Display>(value: Option<T>) -> String {
    value.map_or_else(|| "Unreported".into(), |value| value.to_string())
}

fn short_timestamp(nanos: u64) -> String {
    let Ok(at) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) else {
        return "time unavailable".into();
    };
    format!("{} {:02}:{:02} UTC", at.date(), at.hour(), at.minute())
}

fn latest_value_text(series: &MetricSeries, latest: &MetricLatestValue) -> String {
    if latest.no_recorded_value {
        return "No recorded value".into();
    }
    let unit = &series.unit;
    match series.kind {
        MetricKind::Gauge | MetricKind::Sum => measured(latest.number, unit),
        MetricKind::Histogram | MetricKind::ExponentialHistogram | MetricKind::Summary => {
            let count = latest
                .count
                .map_or_else(|| "—".into(), |count| count.to_string());
            let sum = measured(latest.sum, unit);
            format!("count {count} · sum {sum}")
        }
    }
}

fn catalog_row_value(row: &MetricSeriesEntry, multiple_sources: bool) -> String {
    let mut parts = Vec::new();
    match row.latest_value.as_ref() {
        Some(latest) => parts.push(latest_value_text(&row.series, latest)),
        None if !row.series.unit.is_empty() => parts.push(visible_text(&row.series.unit)),
        None => {}
    }
    let _ = multiple_sources;
    parts.push(format!("latest {}", short_timestamp(row.latest_unix_ns)));
    parts.join(" · ")
}

fn series_scope(series: &MetricSeries, source: &agenturm_kernel::ExtensionId) -> String {
    let mut parts = vec![visible_text(&series.name)];
    if let Some(service) = series.service.as_deref() {
        parts.push(format!("service {}", visible_text(service)));
    }
    if let Some(scope) = series.scope.as_deref() {
        parts.push(format!("scope {}", visible_text(scope)));
    }
    parts.push(format!("source {}", source.as_str()));
    parts.join(" · ")
}

/// Distinguishing dimensions for one series: name, unit when reported,
/// service/scope when present, and source. No raw attributes or identifiers.
fn series_descriptor(series: &MetricSeries, source: &agenturm_kernel::ExtensionId) -> Vec<String> {
    let mut lines = vec![visible_text(&series.name)];
    if !series.unit.is_empty() {
        lines.push(format!("Unit {}", visible_text(&series.unit)));
    }
    lines.push(format!("Source {}", source.as_str()));
    if let Some(service) = series.service.as_deref() {
        lines.push(format!("Service {}", visible_text(service)));
    }
    if let Some(scope) = series.scope.as_deref() {
        lines.push(format!("Scope {}", visible_text(scope)));
    }
    lines.push(format!("Kind {}", series.kind.label()));
    if series.kind == MetricKind::Sum && series.temporality != MetricTemporality::Unspecified {
        lines.push(format!("Temporality {}", series.temporality.label()));
    }
    if let Some(monotonic) = series.monotonic {
        lines.push(format!("Monotonic {monotonic}"));
    }
    lines
}

fn series_lines(row: &MetricSeriesEntry) -> Vec<String> {
    let mut lines = series_descriptor(&row.series, &row.key.source_id);
    if let Some(description) = row.description.as_deref() {
        lines.insert(1, format!("Description {}", visible_text(description)));
    }
    if let Some(latest) = row.latest_value.as_ref() {
        lines.push(format!(
            "Latest value {}",
            latest_value_text(&row.series, latest)
        ));
    }
    lines.push(format!("Latest {}", timestamp(row.latest_unix_ns)));
    lines.push("Window  Latest retained point in loaded history".into());
    lines
}

fn measured(value: Option<impl Display>, unit: &str) -> String {
    match value {
        Some(n) if !unit.is_empty() => format!("{n} {}", visible_text(unit)),
        Some(n) => n.to_string(),
        None => "No recorded value".into(),
    }
}

fn point_summary(point: &MetricPoint) -> String {
    let value = match &point.data {
        MetricData::Gauge { value } | MetricData::Sum { value } => {
            measured(*value, &point.series.unit)
        }
        MetricData::Histogram { count, sum, .. }
        | MetricData::ExponentialHistogram { count, sum, .. }
        | MetricData::Summary { count, sum, .. } => {
            let count = count.map_or_else(|| "—".into(), |count| count.to_string());
            let sum = measured(*sum, &point.series.unit);
            format!("count {count}   sum {sum}")
        }
    };
    if !point.no_recorded_value() {
        value
    } else {
        format!("No recorded value  {value}")
    }
}

fn point_lines(row: &MetricPointEntry, exemplar: usize, full: bool) -> Vec<String> {
    let point = &row.point;
    let mut lines = vec![format!(
        "End {}",
        timestamp(row.position.observed_at_unix_ns)
    )];
    if let Some(start) = point.start_unix_ns {
        lines.push(format!("Start {}", timestamp(start)));
    }
    if point.flags != 0 {
        lines.push(format!(
            "Flags {}{}",
            point.flags,
            if point.no_recorded_value() {
                "  No recorded value"
            } else {
                ""
            }
        ));
    }
    if let Some(sample) = point.exemplars.get(exemplar) {
        lines.extend([
            format!(
                "Exemplar {}/{}  Value {}",
                exemplar + 1,
                point.exemplars.len(),
                sample
                    .value
                    .map_or_else(|| "—".into(), |value| value.to_string())
            ),
            format!("  Time {}", timestamp(sample.time_unix_ns)),
        ]);
    }
    let unit = &point.series.unit;
    match &point.data {
        MetricData::Gauge { value } | MetricData::Sum { value } => {
            lines.push(format!("Value {}", measured(*value, unit)));
        }
        MetricData::Histogram {
            count,
            sum,
            min,
            max,
            explicit_bounds,
            bucket_counts,
        } => {
            lines.extend(summary(*count, *sum, unit));
            lines.push(format!("Min {}", measured(*min, unit)));
            lines.push(format!("Max {}", measured(*max, unit)));
            if full {
                for (index, count) in bucket_counts.iter().enumerate() {
                    let lower = explicit_bounds
                        .get(index.wrapping_sub(1))
                        .map_or_else(|| "−∞".into(), ToString::to_string);
                    let upper = explicit_bounds
                        .get(index)
                        .map_or_else(|| "+∞".into(), ToString::to_string);
                    lines.push(format!("Bucket ({lower}, {upper}]  {count}"));
                }
            }
        }
        MetricData::ExponentialHistogram {
            count,
            sum,
            min,
            max,
            scale,
            zero_count,
            zero_threshold,
            positive,
            negative,
        } => {
            lines.extend(summary(*count, *sum, unit));
            lines.push(format!("Min {}", measured(*min, unit)));
            lines.push(format!("Max {}", measured(*max, unit)));
            if let Some(scale) = scale {
                lines.push(format!("Scale {scale}"));
            }
            if let Some(zero_count) = zero_count {
                lines.push(format!("Zero count {zero_count}"));
            }
            if let Some(zero_threshold) = zero_threshold {
                lines.push(format!("Zero threshold {zero_threshold}"));
            }
            if full {
                exponential_rows(&mut lines, "Positive", positive.as_ref());
                exponential_rows(&mut lines, "Negative", negative.as_ref());
            }
        }
        MetricData::Summary {
            count,
            sum,
            quantiles,
        } => {
            lines.extend(summary(*count, *sum, unit));
            if full {
                lines.extend(quantiles.iter().map(|sample| {
                    format!(
                        "Quantile {}  {}",
                        sample.quantile,
                        measured(Some(sample.value), unit)
                    )
                }));
            }
        }
    }
    lines.extend(point_series_descriptor(
        &point.series,
        &row.position.series.source_id,
    ));
    lines
}

/// Point detail already shows the measured unit on each value, so the
/// descriptor carries only distinguishing dimensions and avoids repeating it.
fn point_series_descriptor(
    series: &MetricSeries,
    source: &agenturm_kernel::ExtensionId,
) -> Vec<String> {
    let mut parts = vec![visible_text(&series.name)];
    if let Some(service) = series.service.as_deref() {
        parts.push(format!("service {}", visible_text(service)));
    }
    if let Some(scope) = series.scope.as_deref() {
        parts.push(format!("scope {}", visible_text(scope)));
    }
    parts.push(format!("source {}", source.as_str()));
    vec![format!("Series {}", parts.join(" · "))]
}

fn summary(
    count: Option<u64>,
    sum: Option<agenturm_kernel::metric::MetricFloat>,
    unit: &str,
) -> [String; 2] {
    [
        format!(
            "Count {}",
            count.map_or_else(|| "—".into(), |count| count.to_string())
        ),
        format!("Sum {}", measured(sum, unit)),
    ]
}

fn exponential_rows(lines: &mut Vec<String>, title: &str, buckets: Option<&ExponentialBuckets>) {
    if let Some(buckets) = buckets {
        for (index, count) in buckets.bucket_counts.iter().enumerate() {
            let bucket = i64::from(buckets.offset) + index as i64;
            lines.push(format!("{title} bucket {bucket}  {count}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::metric::{MetricExemplar, MetricKind, MetricNumber, MetricTemporality};
    use ratatui::{Terminal, backend::TestBackend};

    fn render(terminal: &mut Terminal<TestBackend>, browser: &mut MetricBrowser) -> String {
        terminal
            .draw(|frame| browser.draw(frame, false, None))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn operator_metric_times_are_utc_and_preserve_subsecond_order() {
        assert_eq!(timestamp(1_000_000_000), "1970-01-01 00:00:01 UTC");
        assert_eq!(
            timestamp(1_000_000_007),
            "1970-01-01 00:00:01.000000007 UTC"
        );
    }

    #[test]
    fn metric_catalog_keeps_its_scope_visible_while_reading_and_reporting_status() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        for (scope, heading) in [
            (None, "All authorized metric sources"),
            (Some(source), "Selected metric source"),
        ] {
            let mut browser = MetricBrowser::scoped(
                MetricHistoryPage::Series {
                    snapshot_id: 4.into(),
                    rows: vec![],
                    next: None,
                },
                scope,
            )
            .unwrap();
            for (width, height) in [(60, 18), (80, 24), (120, 30)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                for (status, notice) in [
                    (None, "Reading pinned metric history"),
                    (Some("Metric read unavailable"), "Metric read unavailable"),
                ] {
                    terminal
                        .draw(|frame| browser.draw(frame, true, status))
                        .unwrap();
                    let text = terminal.backend().to_string();
                    assert!(text.contains(heading));
                    assert!(text.contains(notice));
                }
            }
        }
    }

    #[test]
    fn metric_subviews_keep_the_scoped_footer_status() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        for (scope, expected) in [
            (None, "All authorized metric sources · pinned history"),
            (
                Some(source.clone()),
                "Selected metric source · pinned history",
            ),
        ] {
            let series = MetricSeries {
                id: "1".repeat(64),
                name: "agent.latency".into(),
                unit: "ms".into(),
                service: None,
                scope: None,
                kind: MetricKind::Gauge,
                temporality: MetricTemporality::Unspecified,
                monotonic: None,
            };
            let key = MetricSeriesKey {
                source_id: source.clone(),
                series_id: series.id.clone(),
            };
            let entry = MetricSeriesEntry {
                key: key.clone(),
                series: series.clone(),
                latest_unix_ns: 16,
                description: None,
                latest_value: None,
            };
            let mut browser = MetricBrowser::scoped(
                MetricHistoryPage::Series {
                    snapshot_id: 4.into(),
                    rows: vec![entry],
                    next: None,
                },
                scope,
            )
            .unwrap();
            let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
            browser.series_detail = Some(Scroll::default());
            assert!(render(&mut terminal, &mut browser).contains(expected));
            browser.series_detail = None;

            let point = MetricPoint {
                series,
                start_unix_ns: None,
                flags: 0,
                data: MetricData::Gauge {
                    value: Some(MetricNumber::Int(1)),
                },
                exemplars: Vec::new(),
            };
            let position = MetricPointPosition {
                series: key,
                snapshot_id: 4.into(),
                observed_at_unix_ns: 16,
                event_id: point.event_id(16),
            };
            browser.history = Some(PointHistory {
                series: position.series.clone(),
                series_meta: point.series.clone(),
                pages: Pages::new(vec![MetricPointEntry { position, point }], None),
            });
            assert!(render(&mut terminal, &mut browser).contains(expected));
            browser.detail = Some(PointDetail::default());
            assert!(render(&mut terminal, &mut browser).contains(expected));
            browser.trace = Some(TraceDetail {
                evidence: None,
                scroll: Scroll::default(),
            });
            assert!(render(&mut terminal, &mut browser).contains(expected));
        }
    }

    #[test]
    fn metric_catalog_and_detail_scroll_support_home_and_end() {
        let mut scroll = Scroll {
            offset: 3,
            max_offset: 12,
        };
        assert!(scroll.key(KeyCode::End));
        assert_eq!(scroll.offset, 12);
        assert!(scroll.key(KeyCode::Home));
        assert_eq!(scroll.offset, 0);

        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let entry = |id: &str, name: &str| MetricSeriesEntry {
            key: MetricSeriesKey {
                source_id: source.clone(),
                series_id: id.into(),
            },
            series: MetricSeries {
                id: id.into(),
                name: name.into(),
                unit: "ms".into(),
                service: None,
                scope: None,
                kind: MetricKind::Gauge,
                temporality: MetricTemporality::Unspecified,
                monotonic: None,
            },
            latest_unix_ns: 1,
            description: None,
            latest_value: None,
        };
        let mut browser = MetricBrowser::new(MetricHistoryPage::Series {
            snapshot_id: 4.into(),
            rows: vec![
                entry(&"1".repeat(64), "first"),
                entry(&"2".repeat(64), "last"),
            ],
            next: None,
        })
        .unwrap();
        assert_eq!(browser.catalog.current.selection.selected(), Some(0));
        assert!(matches!(
            browser.key(KeyCode::End, false),
            MetricInput::Handled
        ));
        assert_eq!(
            browser
                .catalog
                .current
                .selected()
                .map(|row| row.series.name.as_str()),
            Some("last")
        );
        assert!(matches!(
            browser.key(KeyCode::Home, false),
            MetricInput::Handled
        ));
        assert_eq!(
            browser
                .catalog
                .current
                .selected()
                .map(|row| row.series.name.as_str()),
            Some("first")
        );
    }

    #[test]
    fn metric_history_points_show_time_dimensions_and_unit_once_without_inferred_rate() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let series = MetricSeries {
            id: "1".repeat(64),
            name: "agent.latency".into(),
            unit: "ms".into(),
            service: Some("telemetry-service".into()),
            scope: Some("sdk.fixture".into()),
            kind: MetricKind::Gauge,
            temporality: MetricTemporality::Unspecified,
            monotonic: None,
        };
        let key = MetricSeriesKey {
            source_id: source,
            series_id: series.id.clone(),
        };
        let entry = MetricSeriesEntry {
            key: key.clone(),
            series: series.clone(),
            latest_unix_ns: 1_000_000_000,
            description: Some("Previously retained request duration".into()),
            latest_value: Some(MetricLatestValue {
                number: Some(MetricNumber::Int(17)),
                count: None,
                sum: None,
                no_recorded_value: false,
            }),
        };
        let mut browser = MetricBrowser::new(MetricHistoryPage::Series {
            snapshot_id: 4.into(),
            rows: vec![entry],
            next: None,
        })
        .unwrap();
        let catalog = browser.loaded_view();
        assert!(catalog.rows[0].label.contains("agent.latency"));
        assert!(
            catalog.rows[0].value.starts_with("17 ms · ")
                && catalog.rows[0].value.contains("latest "),
            "{}",
            catalog.rows[0].value
        );
        assert_eq!(catalog.rows[0].value.matches("ms").count(), 1);
        assert!(!catalog.rows[0].value.contains("series "));
        assert!(!catalog.rows[0].value.contains(&series.id));
        assert!(!catalog.rows[0].value.contains("Gauge"));
        assert!(!catalog.rows[0].value.to_lowercase().contains("rate"));

        let MetricInput::Read(query) = browser.key(KeyCode::Enter, false) else {
            panic!("open series");
        };
        assert!(matches!(
            *query,
            MetricHistoryQuery::Points { ref series, snapshot_id, .. }
                if *series == key && snapshot_id == 4.into()
        ));
        let point = MetricPoint {
            series: series.clone(),
            start_unix_ns: None,
            flags: 0,
            data: MetricData::Gauge {
                value: Some(MetricNumber::Int(17)),
            },
            exemplars: Vec::new(),
        };
        let position = MetricPointPosition {
            series: key.clone(),
            snapshot_id: 4.into(),
            observed_at_unix_ns: 2_000_000_000,
            event_id: point.event_id(2_000_000_000),
        };
        assert!(browser.apply(MetricHistoryPage::Points {
            snapshot_id: 4.into(),
            rows: vec![MetricPointEntry {
                position,
                point: point.clone(),
            }],
            next: None,
        }));
        let view = browser.loaded_view();
        let mut text = view.scope.clone();
        text.push('\n');
        text.push_str(
            &view
                .rows
                .iter()
                .map(|row| format!("{} {}", row.label, row.value))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        assert!(text.contains("1970-01-01 00:00:02 UTC"), "{text}");
        assert!(text.contains("17 ms"), "{text}");
        assert!(
            text.contains("agent.latency · service telemetry-service"),
            "{text}"
        );
        assert!(text.contains("scope sdk.fixture"), "{text}");
        assert!(
            !text.contains("Start "),
            "missing start is not shown: {text}"
        );
        assert!(
            !text.contains("Flags "),
            "zero flags are technical only: {text}"
        );
        assert!(!text.contains("Unreported"), "{text}");
        assert!(!text.contains("Unit ms"), "unit is not repeated: {text}");
        assert!(
            !text.contains("/s") && !text.contains("rate"),
            "no inferred rate: {text}"
        );
        assert_eq!(text.matches("17 ms").count(), 1, "value shown once: {text}");

        // One isolated point cannot produce a trend or rate display.
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        assert!(matches!(
            browser.key(KeyCode::Enter, false),
            MetricInput::Handled
        ));
        let screen = render(&mut terminal, &mut browser);
        assert!(screen.contains("Value 17 ms"), "{screen}");
        assert!(!screen.to_lowercase().contains("rate"));
        assert!(!screen.contains("Trend"));
    }

    #[test]
    fn metric_history_rejects_points_with_a_different_unit_or_series_metadata() {
        let source = ExtensionId::parse("otlp.fixture").unwrap();
        let series = MetricSeries {
            id: "1".repeat(64),
            name: "agent.latency".into(),
            unit: "ms".into(),
            service: None,
            scope: None,
            kind: MetricKind::Gauge,
            temporality: MetricTemporality::Unspecified,
            monotonic: None,
        };
        let key = MetricSeriesKey {
            source_id: source,
            series_id: series.id.clone(),
        };
        let entry = MetricSeriesEntry {
            key: key.clone(),
            series: series.clone(),
            latest_unix_ns: 1,
            description: None,
            latest_value: None,
        };
        let mut browser = MetricBrowser::new(MetricHistoryPage::Series {
            snapshot_id: 4.into(),
            rows: vec![entry],
            next: None,
        })
        .unwrap();
        let MetricInput::Read(_) = browser.key(KeyCode::Enter, false) else {
            panic!("open series");
        };
        let mut mixed = series.clone();
        mixed.unit = "bytes".into();
        let point = MetricPoint {
            series: mixed,
            start_unix_ns: None,
            flags: 0,
            data: MetricData::Gauge {
                value: Some(MetricNumber::Int(3)),
            },
            exemplars: Vec::new(),
        };
        let position = MetricPointPosition {
            series: key,
            snapshot_id: 4.into(),
            observed_at_unix_ns: 1,
            event_id: point.event_id(1),
        };
        assert!(!browser.apply(MetricHistoryPage::Points {
            snapshot_id: 4.into(),
            rows: vec![MetricPointEntry { position, point }],
            next: None,
        }));
        assert!(browser.history.is_none());
        assert!(browser.catalog.current.rows.len() == 1);
    }

    #[test]
    fn metric_browser_keeps_exact_selection_through_pinned_points_and_exemplar() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let snapshot = 10.into();
            let source = ExtensionId::parse("otlp.fixture").unwrap();
            let series = MetricSeries {
                id: "1".repeat(64),
                name: "agent.latency".into(),
                unit: "ms".into(),
                service: Some("telemetry-service".into()),
                scope: Some("sdk.fixture".into()),
                kind: MetricKind::Gauge,
                temporality: MetricTemporality::Unspecified,
                monotonic: None,
            };
            let key = MetricSeriesKey {
                source_id: source,
                series_id: series.id.clone(),
            };
            let mut other = series.clone();
            other.id = "2".repeat(64);
            other.name = "agent.sibling".into();
            other.service = Some("different-service".into());
            let sibling = MetricSeriesEntry {
                key: MetricSeriesKey {
                    series_id: other.id.clone(),
                    ..key.clone()
                },
                series: other,
                latest_unix_ns: 15,
                description: None,
                latest_value: None,
            };
            let selected = MetricSeriesEntry {
                key: key.clone(),
                series: series.clone(),
                latest_unix_ns: 16,
                description: Some("Previously retained request duration".into()),
                latest_value: None,
            };
            let series_page = |rows, next| MetricHistoryPage::Series {
                snapshot_id: snapshot,
                rows,
                next,
            };
            let mut browser = MetricBrowser::new(series_page(vec![sibling.clone()], None)).unwrap();
            assert!(render(&mut terminal, &mut browser).contains("OTLP series"));
            let query = |browser: &mut MetricBrowser, text: &str| {
                for key in
                    std::iter::once(KeyCode::Char('/')).chain(text.chars().map(KeyCode::Char))
                {
                    assert!(matches!(browser.key(key, false), MetricInput::Handled));
                }
                let MetricInput::Read(query) = browser.key(KeyCode::Enter, false) else {
                    panic!("catalog search should submit a retained read");
                };
                assert!(matches!(
                    query.as_ref(), MetricHistoryQuery::Series { search, after: None, snapshot_id: Some(at), .. }
                    if search.as_deref() == Some(text) && *at == snapshot
                ));
            };
            query(&mut browser, "missing");
            assert!(browser.apply(series_page(Vec::new(), None)));
            assert!(
                render(&mut terminal, &mut browser).contains("No matching retained metric series")
            );
            let MetricInput::Read(reset) = browser.key(KeyCode::Esc, false) else {
                panic!("reset should submit the unfiltered catalog");
            };
            assert!(matches!(
                reset.as_ref(),
                MetricHistoryQuery::Series {
                    search: None,
                    after: None,
                    ..
                }
            ));
            assert!(browser.apply(series_page(vec![sibling.clone()], None)));
            let search = "RETAINED REQUEST DURATION";
            query(&mut browser, search);
            let next = MetricSeriesPosition {
                series: key.clone(),
                snapshot_id: snapshot,
                source_filter: None,
                search: Some(search.into()),
            };
            let mismatched = MetricSeriesPosition {
                search: None,
                ..next.clone()
            };
            assert!(!browser.apply(series_page(vec![selected.clone()], Some(mismatched))));
            assert!(render(&mut terminal, &mut browser).contains("agent.sibling"));
            query(&mut browser, search);
            assert!(browser.apply(series_page(vec![selected], Some(next.clone()))));
            let screen = render(&mut terminal, &mut browser);
            assert!(screen.contains("agent.latency") && !screen.contains("agent.sibling"));
            assert!(matches!(
                browser.key(KeyCode::Char('d'), false),
                MetricInput::Handled
            ));
            let screen = render(&mut terminal, &mut browser);
            assert!(screen.contains("Metric series details"));
            assert!(screen.contains("Previously retained request duration"));
            let MetricInput::Read(query) = browser.key(KeyCode::Enter, false) else {
                panic!("open a selected metric series");
            };
            assert!(matches!(
                *query, MetricHistoryQuery::Points { series, snapshot_id, .. }
                if series == key && snapshot_id == snapshot,
            ));
            let point = MetricPoint {
                series,
                start_unix_ns: None,
                flags: 0,
                data: MetricData::Gauge {
                    value: Some(MetricNumber::Int(0)),
                },
                exemplars: vec![MetricExemplar {
                    time_unix_ns: 15,
                    value: Some(MetricNumber::Int(0)),
                    trace_id: Some("3".repeat(32)),
                    span_id: Some("4".repeat(16)),
                }],
            };
            let position = MetricPointPosition {
                series: key,
                snapshot_id: snapshot,
                observed_at_unix_ns: 16,
                event_id: point.event_id(16),
            };
            let page = MetricHistoryPage::Points {
                snapshot_id: snapshot,
                rows: vec![MetricPointEntry {
                    position: position.clone(),
                    point,
                }],
                next: None,
            };
            assert!(browser.apply(page));
            assert!(render(&mut terminal, &mut browser).contains("Metric points"));
            assert!(matches!(
                browser.key(KeyCode::Enter, false),
                MetricInput::Handled
            ));
            let screen = render(&mut terminal, &mut browser);
            assert!(screen.contains("Value 0 ms"));
            assert!(screen.contains("Exemplar 1/1"));
            assert!(!screen.contains("No recorded value"));
            assert!(screen.contains("Series agent.latency"));
            let MetricInput::Read(request) = browser.key(KeyCode::Enter, false) else {
                panic!("resolve exact metric exemplar");
            };
            assert!(matches!(
                *request, MetricHistoryQuery::Exemplar { point, exemplar_index: 0 } if point == position,
            ));
            assert!(browser.apply(MetricHistoryPage::Exemplar { trace: None }));
            assert!(render(&mut terminal, &mut browser).contains("No exact retained trace span"));
            for _ in 0..3 {
                assert!(matches!(
                    browser.key(KeyCode::Esc, false),
                    MetricInput::Handled
                ));
            }
            let screen = render(&mut terminal, &mut browser);
            assert!(screen.contains("Metric series details") && screen.contains("agent.latency"));
            assert!(matches!(
                browser.key(KeyCode::Esc, false),
                MetricInput::Handled
            ));
            assert!(render(&mut terminal, &mut browser).contains("›  agent.latency"));
            let MetricInput::Read(older) = browser.key(KeyCode::Char(']'), false) else {
                panic!("read the next page of the same pinned catalog search");
            };
            assert!(matches!(older.as_ref(),
                MetricHistoryQuery::Series { search: Some(query), after: Some(cursor), snapshot_id: Some(at), .. }
                if query == search && cursor == &next && *at == snapshot
            ));
            assert!(browser.apply(series_page(Vec::new(), None)));
            assert!(matches!(
                browser.key(KeyCode::Char('['), false),
                MetricInput::Handled
            ));
            assert!(render(&mut terminal, &mut browser).contains("›  agent.latency"));
            assert!(matches!(
                browser.key(KeyCode::Char('/'), false),
                MetricInput::Handled
            ));
            for _ in search.chars() {
                assert!(matches!(
                    browser.key(KeyCode::Backspace, false),
                    MetricInput::Handled
                ));
            }
            assert!(
                matches!(browser.key(KeyCode::Enter, false), MetricInput::Read(query)
                if matches!(query.as_ref(), MetricHistoryQuery::Series { search: None, after: None, .. }))
            );
            assert!(browser.apply(series_page(vec![sibling], None)));
            assert!(matches!(
                browser.key(KeyCode::Esc, false),
                MetricInput::Back
            ));
        }
    }
}
