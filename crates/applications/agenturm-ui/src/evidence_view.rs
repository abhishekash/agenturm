//! Tables for the app's already-scoped, metadata-only evidence projections.

use super::TraceOperationTarget;
use super::work_log::{WorkLogEntry, WorkLogFilter};
use super::{draw_view_bar, heading_style, label_style, panel, selection_style};
use super::{visible_text, wrap_display_width};
use crate::theme;
use agenturm_kernel::{ExtensionId, MetricRow};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, HighlightSpacing, Paragraph, Row, Table, TableState};
use std::collections::BTreeMap;

pub type EvidenceTables = BTreeMap<ExtensionId, EvidenceTable>;

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct EvidenceTable {
    pub spec: EvidenceSpec,
    pub rows: Vec<EvidenceRow>,
    pub context: Vec<MetricRow>,
    /// Sparse Activity projection from admitted NativeRequest facts, not rendered cell text.
    pub native_request_rows: std::collections::BTreeSet<usize>,
    /// Exact operation identities reported by each trace group, aligned with
    /// `rows`. Other evidence tables leave these lists empty.
    pub operation_targets: Vec<Vec<TraceOperationTarget>>,
    /// Typed work-log entries aligned with `rows` for the developer work
    /// log. Empty for every other evidence table.
    pub work_log: Vec<WorkLogEntry>,
    /// Exact machine references aligned with `rows`, shown only when the
    /// References toggle is enabled. Ordinary rows stay human-readable.
    pub references: Vec<Vec<MetricRow>>,
    /// Technical references (`#` toggle) are appended to the selected
    /// detail only when true; ordinary rows never show source ids.
    pub show_references: bool,
    /// Active loaded work-log filter for this pane (All for other tables).
    pub work_log_filter: WorkLogFilter,
    /// Empty host/archive tables stay one pane: no empty detail side pane.
    pub plain_empty: bool,
}

#[derive(Debug, Eq, PartialEq, Clone, Copy)]
pub struct EvidenceSpec {
    pub title: &'static str,
    pub inspector: &'static str,
    pub columns: &'static [(&'static str, u16)],
    pub empty: &'static str,
}

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct EvidenceRow {
    pub cells: Vec<String>,
    pub details: Vec<MetricRow>,
}

impl EvidenceSpec {
    pub fn table(self, rows: Vec<EvidenceRow>) -> EvidenceTable {
        EvidenceTable {
            spec: self,
            operation_targets: vec![Vec::new(); rows.len()],
            rows,
            context: Vec::new(),
            native_request_rows: Default::default(),
            work_log: Vec::new(),
            references: Vec::new(),
            show_references: false,
            work_log_filter: WorkLogFilter::All,
            plain_empty: false,
        }
    }
}

pub(super) fn header(
    frame: &mut Frame,
    model: &super::UiModel,
    area: Rect,
    pointer: Option<&mut super::workspace::navigation::Pointer>,
) {
    let [brand, tabs] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(area);
    let coverage = if model.truncated {
        " · partial page"
    } else {
        ""
    };
    let heading = if model
        .selected_evidence()
        .is_some_and(EvidenceTable::is_work_log)
    {
        // The work log is a reading surface, not a counter: never show
        // event totals here. Coverage stays explicit instead.
        format!(" Agenturm   ·   Work log{coverage}")
    } else {
        format!(
            " Agenturm   ·   {} observations{coverage}",
            model.observations
        )
    };
    frame.render_widget(Paragraph::new(heading).style(heading_style()), brand);
    draw_view_bar(frame, model, tabs, pointer);
}

pub(super) fn loading(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    _inspector: &str,
    elapsed: Option<std::time::Duration>,
) {
    let [brand, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    frame.render_widget(
        Paragraph::new(format!(" Agenturm / {title}")).style(heading_style()),
        brand,
    );
    // One delayed loading line: fast reads paint no loading flash, slow reads
    // paint one line with no spinner echo and no empty side pane.
    let line = match elapsed {
        Some(elapsed) => crate::components::state::loading_line("history", elapsed),
        None => Some("Loading history…".into()),
    };
    frame.render_widget(
        Paragraph::new(line.unwrap_or_default()).block(panel(title)),
        body,
    );
}

fn panes(frame: &mut Frame, area: Rect) -> (Rect, Rect) {
    let [list, inspector] = if area.width >= 96 {
        crate::components::columns(frame, area, Constraint::Percentage(58))
    } else {
        Layout::vertical([
            Constraint::Min(3),
            Constraint::Length((area.height / 2).clamp(3, 10)),
        ])
        .areas(area)
    };
    (list, inspector)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Inspection {
    offset: usize,
}

impl Inspection {
    pub(super) fn clamp(&mut self, limit: usize) {
        self.offset = self.offset.min(limit);
    }

    #[cfg(test)]
    pub(super) fn offset(&self) -> usize {
        self.offset
    }

    pub(super) fn key(&mut self, key: KeyCode, page: usize, limit: usize) {
        self.offset = match key {
            KeyCode::PageDown => self.offset.saturating_add(page),
            KeyCode::PageUp => self.offset.saturating_sub(page),
            KeyCode::Down | KeyCode::Char('j') => self.offset.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => self.offset.saturating_sub(1),
            _ => self.offset,
        }
        .min(limit);
    }
}

impl EvidenceTable {
    /// The developer work log: rows are typed actions, not raw events.
    pub fn is_work_log(&self) -> bool {
        self.spec.title == "Work log" || !self.work_log.is_empty()
    }

    /// All-source and selected-session trace tables keep their scope in the
    /// title while preserving linked-operation navigation.
    pub(crate) fn is_traces(&self) -> bool {
        self.spec.title == "Traces" || self.spec.title.starts_with("Traces · ")
    }

    pub(crate) fn has_references(&self, selected: usize) -> bool {
        self.references
            .get(selected)
            .is_some_and(|references| !references.is_empty())
            || self.work_log.get(selected).is_some()
    }

    /// Exact references attached to one row, shared by the detail view,
    /// filter matching and selected-row copy/export.
    pub(crate) fn reference_rows(&self, selected: usize) -> Vec<MetricRow> {
        let mut lines = Vec::new();
        if let Some(entry) = self.work_log.get(selected) {
            lines.extend(entry.reference_lines().into_iter().map(|line| {
                let (label, value) = line.split_once("  ").unwrap_or((line.as_str(), ""));
                MetricRow {
                    label: label.to_owned(),
                    value: value.to_owned(),
                }
            }));
        }
        if let Some(references) = self.references.get(selected) {
            lines.extend(references.iter().cloned());
        }
        lines
    }

    fn details(&self, selected: usize) -> impl Iterator<Item = &MetricRow> {
        self.context.iter().chain(
            self.rows
                .get(selected)
                .into_iter()
                .flat_map(|row| row.details.iter()),
        )
    }

    fn has_detail(&self, selected: usize) -> bool {
        self.details(selected).next().is_some()
    }

    pub(super) fn open_inspection(&self, selected: usize) -> Option<Inspection> {
        self.has_detail(selected).then(Inspection::default)
    }

    pub(super) fn inspection_limit(&self, selected: usize, width: u16, page: usize) -> usize {
        self.detail_view(selected, width.saturating_sub(2).max(1))
            .len()
            .saturating_sub(page)
    }

    fn detail_view(&self, selected: usize, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if !self.context.is_empty() {
            lines.extend(detail_lines(self.context.iter(), width));
        }
        if let Some(row) = self.rows.get(selected) {
            lines.extend(detail_lines(row.details.iter(), width));
        }
        if self.show_references {
            let references = self.reference_rows(selected);
            lines.extend(detail_lines(references.iter(), width));
        }
        lines
    }

    pub(super) fn draw_expanded(
        &self,
        frame: &mut Frame,
        area: Rect,
        selected: usize,
        inspection: &Inspection,
    ) {
        self.draw_expanded_filtered(frame, area, None, selected, inspection);
    }

    pub(super) fn draw_expanded_filtered(
        &self,
        frame: &mut Frame,
        area: Rect,
        visible: Option<&[usize]>,
        selected_position: usize,
        inspection: &Inspection,
    ) {
        let selected = visible.map_or(Some(selected_position), |rows| {
            rows.get(selected_position).copied()
        });
        let width = area.width.saturating_sub(2).max(1);
        let height = usize::from(area.height.saturating_sub(2));
        let lines = selected.map_or_else(
            || self.no_match_detail(width),
            |row| self.detail_view(row, width),
        );
        let offset = inspection.offset.min(lines.len().saturating_sub(height));
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(offset)
                    .take(height)
                    .collect::<Vec<_>>(),
            )
            .block(panel(self.spec.inspector)),
            area,
        );
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, selected: usize) {
        self.draw_with_inspector(frame, area, selected, false);
    }

    pub(super) fn draw_with_inspector(
        &self,
        frame: &mut Frame,
        area: Rect,
        selected: usize,
        expandable: bool,
    ) {
        self.draw_with_inspector_filtered(frame, area, None, selected, expandable);
    }

    pub(super) fn draw_with_inspector_filtered(
        &self,
        frame: &mut Frame,
        area: Rect,
        visible: Option<&[usize]>,
        selected_position: usize,
        expandable: bool,
    ) {
        let selected = visible.map_or(Some(selected_position), |rows| {
            rows.get(selected_position).copied()
        });
        if self.plain_empty && self.rows.is_empty() {
            self.draw_list_filtered(frame, area, visible, selected_position);
            return;
        }
        let (list, inspector) = panes(frame, area);
        self.draw_list_filtered(frame, list, visible, selected_position);
        let width = inspector.width.saturating_sub(2).max(1);
        let height = usize::from(inspector.height.saturating_sub(2));
        let mut lines = match selected {
            None => self.no_match_detail(width),
            Some(selected) if self.has_detail(selected) => self.detail_view(selected, width),
            Some(_) => vec![
                Line::from("No recorded detail for this selected row."),
                Line::styled(
                    "Select another row or press Enter for the recorded evidence.",
                    theme::muted(),
                ),
            ],
        };
        if lines.len() > height {
            lines.truncate(height);
            if let Some(last) = lines.last_mut() {
                let hint = if expandable && selected.is_some() {
                    "… Enter to read the full detail"
                } else {
                    "… widen the terminal for more detail"
                };
                *last = Line::from(hint).style(theme::muted());
            }
        }
        frame.render_widget(
            Paragraph::new(lines).block(panel(self.spec.inspector)),
            inspector,
        );
    }

    fn no_match_detail(&self, width: u16) -> Vec<Line<'static>> {
        std::iter::once(Line::from("No matching row selected."))
            .chain(detail_lines(self.context.iter(), width))
            .collect()
    }

    #[allow(dead_code)]
    fn draw_list(&self, frame: &mut Frame, area: Rect, selected: usize) {
        self.draw_list_filtered(frame, area, None, selected);
    }

    pub(super) fn draw_list_filtered(
        &self,
        frame: &mut Frame,
        area: Rect,
        visible: Option<&[usize]>,
        selected: usize,
    ) {
        let count = visible.map_or(self.rows.len(), <[usize]>::len);
        if count == 0 {
            let line = if visible.is_some() {
                if self.is_work_log() {
                    self.work_log_filter.empty_message()
                } else {
                    "No loaded row matches these filters.".to_owned()
                }
            } else {
                crate::components::state::SourceState::Empty {
                    reason: self.spec.empty,
                    remedy: None,
                }
                .line()
            };
            frame.render_widget(
                Paragraph::new(line)
                    .wrap(ratatui::widgets::Wrap { trim: true })
                    .block(panel(self.spec.title)),
                area,
            );
            return;
        }

        let columns = self
            .spec
            .columns
            .iter()
            .map(|&(_, weight)| Constraint::Fill(weight));
        let header =
            Row::new(self.spec.columns.iter().map(|&(title, _)| title)).style(heading_style());
        // Rows and the column header each occupy one line inside the border.
        let capacity = usize::from(area.height.saturating_sub(3));
        let selected = selected.min(count - 1);
        let start = (selected + 1).saturating_sub(capacity);
        let rows = (start..count.min(start + capacity)).filter_map(|position| {
            let index = visible.map_or(position, |indices| indices[position]);
            let row = self.rows.get(index)?;
            Some(
                Row::new(row.cells.iter().enumerate().map(|(column, value)| {
                    let cell = Cell::from(visible_text(value));
                    if self.spec.columns.get(column).is_some_and(|(name, _)| {
                        matches!(
                            *name,
                            "Result" | "Severity" | "Root result" | "State" | "Status" | "Coverage"
                        )
                    }) {
                        cell.style(theme::status(value))
                    } else {
                        cell
                    }
                }))
                .style({
                    let mut style = theme::row(index);
                    // User requests and lifecycle turns are reading
                    // boundaries in the log; keep them visually distinct.
                    if self
                        .work_log
                        .get(index)
                        .is_some_and(WorkLogEntry::turn_boundary)
                    {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    style
                }),
            )
        });
        let mut cursor = TableState::default().with_selected(Some(selected.saturating_sub(start)));
        let table = Table::new(rows, columns)
            .block(panel(self.spec.title))
            .header(header)
            .row_highlight_style(selection_style())
            .highlight_spacing(HighlightSpacing::Always)
            .highlight_symbol("› ");
        frame.render_stateful_widget(table, area, &mut cursor);
    }
}

fn detail_lines<'a>(
    details: impl Iterator<Item = &'a MetricRow>,
    width: u16,
) -> impl Iterator<Item = Line<'static>> {
    details.flat_map(move |detail| {
        let label = visible_text(&detail.label);
        // Hang continuation lines at the value, not underneath the label.
        // Long labels get their own row rather than starving the evidence.
        let width = usize::from(width.max(1));
        let indent = Span::raw(&label).width() + 2;
        let mut lines = Vec::new();
        let separate = indent + 12 > width;
        if separate {
            lines.extend(
                wrap_display_width(&label, width)
                    .into_iter()
                    .map(|l| Line::styled(l, label_style())),
            );
        }
        let indent = if separate { 0 } else { indent };
        for (i, value) in wrap_display_width(&detail.value, width - indent)
            .into_iter()
            .enumerate()
        {
            let prefix = if i == 0 && !separate {
                format!("{label}  ")
            } else {
                " ".repeat(indent)
            };
            lines.push(Line::from(vec![
                Span::styled(prefix, label_style()),
                Span::raw(value),
            ]));
        }
        lines
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    const SPEC: EvidenceSpec = EvidenceSpec {
        title: "Activity",
        inspector: "Event detail",
        columns: &[("Time", 3), ("Type", 2), ("Result", 2), ("Action", 4)],
        empty: "No recorded activity.",
    };

    fn table(details: Vec<MetricRow>) -> EvidenceTable {
        let mut table = SPEC.table(vec![EvidenceRow {
            cells: vec![
                "12:00:00".into(),
                "Tool".into(),
                "failed".into(),
                "shell".into(),
            ],
            details,
        }]);
        table.context = vec![
            MetricRow {
                label: "Source".into(),
                value: "harness.fixture".into(),
            },
            MetricRow {
                label: "Session".into(),
                value: "session-1".into(),
            },
        ];
        table
    }

    fn render(table: &EvidenceTable, width: u16, height: u16, selected: usize) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| table.draw_with_inspector(frame, frame.area(), selected, true))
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
    fn selected_evidence_separates_page_context_from_row_attribution() {
        let table = table(vec![MetricRow {
            label: "Result".into(),
            value: "failed · recorded at the exact event".into(),
        }]);
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let text = render(&table, width, height, 0);
            for marker in [
                "Source",
                "harness.fixture",
                "Result",
                "recorded at the exact event",
            ] {
                assert!(text.contains(marker), "{width}×{height}: {marker}\n{text}");
            }
            // Page context precedes the selected row's own attribution.
            let context = text.find("harness.fixture");
            let selected = text.find("recorded at the exact event");
            assert!(
                context
                    .zip(selected)
                    .is_some_and(|(context, selected)| context < selected),
                "{width}×{height}: {text}"
            );
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| table.draw_expanded(frame, frame.area(), 0, &Inspection::default()))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("Source") && text.contains("Result"));
        assert!(table.open_inspection(0).is_some());
        assert!(table.inspection_limit(0, 80, 1) > 0);
    }

    #[test]
    fn loading_renders_one_line_without_an_empty_side_pane() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| loading(frame, frame.area(), "Traces", "Trace detail", None))
            .unwrap();
        let text = terminal.backend().to_string();
        assert_eq!(text.matches("Loading history").count(), 1, "{text}");
        assert!(!text.contains("Waiting for recorded evidence"), "{text}");
    }

    #[test]
    fn technical_references_stay_scoped_sanitized_and_keep_reader_offset() {
        let mut table = table(vec![MetricRow {
            label: "Result".into(),
            value: "failed".into(),
        }]);
        table.context.clear();
        table.references = vec![vec![
            MetricRow {
                label: "Event".into(),
                value: "event-\u{1b}[31m".into(),
            },
            MetricRow {
                label: "Revision".into(),
                value: "7".into(),
            },
        ]];
        assert!(!render(&table, 80, 24, 0).contains("Revision"));
        table.show_references = true;
        let open = render(&table, 80, 24, 0);
        assert!(
            open.contains("Event") && open.contains("Revision"),
            "{open}"
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| table.draw_expanded(frame, frame.area(), 0, &Inspection { offset: 1 }))
            .unwrap();
        let shifted = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(shifted.contains("Revision"), "{shifted}");
        let text = terminal.backend().to_string();
        assert!(!text.chars().any(|ch| ch == '\u{1b}'), "{text:?}");
    }

    #[test]
    fn rows_without_detail_say_so_and_do_not_open_an_inspector() {
        let mut table = table(Vec::new());
        table.context.clear();
        assert!(table.open_inspection(0).is_none());
        let text = render(&table, 80, 24, 0);
        assert!(
            text.contains("No recorded detail for this selected row"),
            "{text}"
        );
    }

    #[test]
    fn empty_projection_never_renders_an_unmatched_rows_detail() {
        let table = table(vec![MetricRow {
            label: "Only on row zero".into(),
            value: "hidden evidence".into(),
        }]);
        for expanded in [false, true] {
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal
                .draw(|f| {
                    if expanded {
                        table.draw_expanded_filtered(
                            f,
                            f.area(),
                            Some(&[]),
                            0,
                            &Inspection::default(),
                        );
                    } else {
                        table.draw_with_inspector_filtered(f, f.area(), Some(&[]), 0, true);
                    }
                })
                .unwrap();
            let text = terminal.backend().to_string();
            assert!(
                text.contains("No matching row selected.") && text.contains("harness.fixture"),
                "{text}"
            );
            assert!(!text.contains("hidden evidence"), "{text}");
        }
    }

    #[test]
    fn a_long_selected_detail_points_to_the_expanded_reader() {
        let table = table(
            (0..12)
                .map(|index| MetricRow {
                    label: format!("Field {index}"),
                    value: "recorded value".into(),
                })
                .collect(),
        );
        let text = render(&table, 80, 24, 0);
        assert!(text.contains("Enter to read the full detail"), "{text}");
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| table.draw_with_inspector(frame, frame.area(), 0, false))
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(
            text.contains("widen the terminal for more detail"),
            "{text}"
        );
    }
}
