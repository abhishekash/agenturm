//! Ratatui rendering for the evidence review inbox. Ordinary rows never show
//! raw IDs or provenance; technical references appear only behind `#`.

use agenturm_kernel::exception_candidates::ExceptionCategory;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::InboxPresentation;
use super::model::{InboxItem, category_label, evidence_line, kind_label};
use super::state::{InboxState, InboxView};
use crate::components;
use crate::{heading_style, label_style, surface, theme};

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
const HORIZONTAL_MIN_WIDTH: u16 = 110;

pub(super) fn queue_capacity_items(width: u16, height: u16, notice: bool) -> usize {
    if width < MIN_WIDTH || height < MIN_HEIGHT {
        return 1;
    }
    let body_height = height.saturating_sub(2 + u16::from(notice));
    let list_height = if width >= HORIZONTAL_MIN_WIDTH {
        body_height
    } else {
        body_height.saturating_sub((body_height / 2).clamp(3, 10))
    };
    let inner_lines = usize::from(list_height.saturating_sub(2));
    ((inner_lines.saturating_sub(1)) / 2).max(1)
}

/// Render the inbox into the frame. The caller should call
/// [`InboxState::set_viewport`] with the same area before navigation.
pub fn draw(frame: &mut Frame, state: &InboxState) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        area,
    );
    let header = Rect::new(area.x, area.y, area.width, 1);
    let footer = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    draw_header(frame, header, state);
    draw_footer(frame, footer, state);

    let notice = state.notice_line();
    let notice_height = u16::from(notice.is_some());
    if let Some(notice) = notice {
        let row = Rect::new(area.x, area.y + 1, area.width, 1);
        let text = theme::clip_cells(&notice, usize::from(area.width));
        frame.render_widget(Paragraph::new(text).style(theme::muted()), row);
    }
    let body = Rect::new(
        area.x,
        area.y + 1 + notice_height,
        area.width,
        area.height.saturating_sub(2 + notice_height),
    );
    match state.view() {
        InboxView::Queue => draw_queue(frame, body, state),
        InboxView::Inspector => draw_inspector(frame, body, state),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, state: &InboxState) {
    let brand = " Agenturm · Evidence review";
    let brand_width = brand.width() as u16;
    let [left, right] =
        Layout::horizontal([Constraint::Length(brand_width), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(brand).style(heading_style()), left);
    let status = state.header_status();
    if !status.is_empty() {
        let width = usize::from(right.width.saturating_sub(1));
        let text = theme::clip_cells(&status, width);
        frame.render_widget(
            Paragraph::new(text).right_aligned().style(theme::muted()),
            right,
        );
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &InboxState) {
    let pairs: &[(&str, &str)] = match state.view() {
        InboxView::Queue => &[
            ("Esc", "back"),
            ("↑↓", "move"),
            ("Enter", "inspect"),
            ("#", "refs"),
            ("f", "filter"),
        ],
        InboxView::Inspector => &[
            ("Esc", "back"),
            ("↑↓", "run"),
            ("Enter", "activate"),
            ("#", "refs"),
            ("PgUp/PgDn", "read"),
        ],
    };
    let line = components::hints(area, pairs, |_, _| {});
    frame.render_widget(Paragraph::new(line).style(theme::footer()), area);
}

fn draw_queue(frame: &mut Frame, body: Rect, state: &InboxState) {
    let (list_area, detail_area) = if body.width >= HORIZONTAL_MIN_WIDTH {
        let [left, right] = components::columns(frame, body, Constraint::Percentage(52));
        (left, right)
    } else {
        let [list, detail] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length((body.height / 2).clamp(3, 10)),
        ])
        .areas(body);
        (list, detail)
    };
    draw_list(frame, list_area, state);
    draw_summary(frame, detail_area, state);
}

fn status_lines(state: &InboxState, width: usize) -> Vec<Line<'static>> {
    let presentation = state.presentation();
    let mut lines = vec![Line::styled(
        theme::clip_cells(presentation.label(), width),
        heading_style(),
    )];
    for line in theme::wrap_cells(presentation.next_action(), width) {
        lines.push(Line::styled(line, theme::muted()));
    }
    if let Some(notice) = state.notice() {
        for line in theme::wrap_cells(notice, width) {
            lines.push(Line::styled(line, theme::muted()));
        }
    }
    lines
}

fn draw_list(frame: &mut Frame, area: Rect, state: &InboxState) {
    let width = usize::from(area.width.saturating_sub(2));
    let height = usize::from(area.height.saturating_sub(2));
    let title = format!(
        " Queue · {} · {} ",
        state.filter().label(),
        state.visible_ids().len()
    );
    let presentation = state.presentation();
    let lines = match presentation {
        InboxPresentation::Loading | InboxPresentation::Unauthorized { .. } => {
            status_lines(state, width)
        }
        _ if state.visible_ids().is_empty() => status_lines(state, width),
        _ => item_lines(state, width, height),
    };
    frame.render_widget(Paragraph::new(lines).block(components::pane(title)), area);
}

fn item_lines(state: &InboxState, width: usize, height: usize) -> Vec<Line<'static>> {
    let visible = state.visible_ids();
    let start = state.scroll().min(visible.len().saturating_sub(1));
    let mut lines = Vec::new();
    let mut previous: Option<ExceptionCategory> = None;
    for id in visible.iter().skip(start) {
        let Some(item) = state.queue().item(id) else {
            continue;
        };
        if previous != Some(item.category) {
            if lines.len() + 3 > height {
                break;
            }
            lines.push(Line::styled(
                category_label(item.category).to_owned(),
                category_style(item.category),
            ));
            previous = Some(item.category);
        }
        if lines.len() + 2 > height {
            break;
        }
        let selected = state.selected_id() == Some(id);
        let marker = if selected { "› " } else { "  " };
        let first = theme::clip_cells(&format!("{marker}{} · {}", item.task, item.owner), width);
        let second = theme::clip_cells(&format!("  {}", item.reason), width);
        let style = if selected {
            components::rich_selection()
        } else {
            Style::default()
        };
        lines.push(Line::styled(first, style));
        lines.push(Line::styled(second, style));
    }
    lines
}

fn category_style(category: ExceptionCategory) -> Style {
    match category {
        ExceptionCategory::Working => theme::status("working"),
        ExceptionCategory::NeedsResponse => theme::status("waiting"),
        ExceptionCategory::ReadyForReview => theme::status("ready"),
        ExceptionCategory::CollectionAttention => theme::foreground(theme::palette().primary),
    }
    .add_modifier(Modifier::BOLD)
}

fn draw_summary(frame: &mut Frame, area: Rect, state: &InboxState) {
    let width = usize::from(area.width.saturating_sub(2));
    let height = usize::from(area.height.saturating_sub(2));
    let presentation = state.presentation();
    let lines = match state.selected_item() {
        Some(item)
            if !matches!(
                presentation,
                InboxPresentation::Loading | InboxPresentation::Unauthorized { .. }
            ) =>
        {
            summary_lines(item, width, height)
        }
        _ => status_lines(state, width),
    };
    frame.render_widget(
        Paragraph::new(lines).block(components::pane(" Selected run ")),
        area,
    );
}

fn summary_lines(item: &InboxItem, width: usize, height: usize) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::styled(
            theme::clip_cells(&format!("{} · {}", item.task, item.owner), width),
            heading_style(),
        ),
        Line::styled(theme::clip_cells(&item.reason, width), Style::default()),
        Line::styled(
            theme::clip_cells(&format!("Latest: {}", item.latest_fact.summary), width),
            Style::default(),
        ),
        Line::styled(
            theme::clip_cells(&format!("Next: {}", item.action.label), width),
            Style::default(),
        ),
        Line::from(format!("Recorded  {}", item.human_time)),
    ];
    for note in item.notes.iter().map(String::as_str).chain(item.route_note) {
        if lines.len() >= height {
            break;
        }
        lines.push(Line::styled(
            theme::clip_cells(&format!("Note: {note}"), width),
            theme::muted(),
        ));
    }
    lines.truncate(height);
    lines
}

fn draw_inspector(frame: &mut Frame, area: Rect, state: &InboxState) {
    let width = usize::from(area.width.saturating_sub(2));
    let height = usize::from(area.height.saturating_sub(2)).max(1);
    let title = match state.selected_item() {
        Some(item) => format!(" Run detail · {} ", category_label(item.category)),
        None => " Run detail ".into(),
    };
    let lines = inspector_lines(state, width);
    let max_start = lines.len().saturating_sub(height);
    let start = state.detail_scroll().min(max_start);
    let visible = lines
        .into_iter()
        .skip(start)
        .take(height)
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(visible).block(components::pane(title)), area);
}

fn inspector_lines(state: &InboxState, width: usize) -> Vec<Line<'static>> {
    let Some(item) = state.selected_item() else {
        return status_lines(state, width);
    };
    let mut lines = vec![
        Line::styled(
            theme::clip_cells(&format!("{} · {}", item.task, item.owner), width),
            heading_style(),
        ),
        Line::styled(theme::clip_cells(&item.reason, width), Style::default()),
        Line::from(vec![
            Span::styled("Latest fact  ", label_style()),
            Span::raw(theme::clip_cells(
                &item.latest_fact.summary,
                width.saturating_sub(13),
            )),
        ]),
        Line::from(vec![
            Span::styled("Next action  ", label_style()),
            Span::raw(theme::clip_cells(
                &item.action.label,
                width.saturating_sub(13),
            )),
        ]),
        Line::from(vec![
            Span::styled("Recorded  ", label_style()),
            Span::raw(theme::clip_cells(
                &item.human_time,
                width.saturating_sub(10),
            )),
        ]),
        Line::from(vec![
            Span::styled("Category  ", label_style()),
            Span::raw(theme::clip_cells(
                &format!(
                    "{} · {}",
                    category_label(item.category),
                    kind_label(item.kind)
                ),
                width.saturating_sub(10),
            )),
        ]),
    ];
    if let Some(route_note) = item.route_note {
        lines.push(Line::from(vec![
            Span::styled("Route  ", label_style()),
            Span::raw(theme::clip_cells(route_note, width.saturating_sub(7))),
        ]));
    }
    if let Some(notice) = state.notice() {
        lines.push(Line::styled(
            theme::clip_cells(notice, width),
            theme::muted(),
        ));
    }
    for note in &item.notes {
        lines.push(Line::from(vec![
            Span::styled("Note  ", label_style()),
            Span::raw(theme::clip_cells(note, width.saturating_sub(6))),
        ]));
    }
    lines.push(Line::styled("Evidence", heading_style()));
    if item.evidence.is_empty() {
        lines.push(Line::styled(
            "  No retained evidence references for this projection.",
            theme::muted(),
        ));
    } else {
        for reference in &item.evidence {
            lines.push(Line::styled(
                theme::clip_cells(&format!("  {}", evidence_line(reference)), width),
                Style::default(),
            ));
        }
    }
    if state.show_references() {
        lines.push(Line::styled("References", heading_style()));
        for row in &item.technical_references {
            let prefix = format!("  {}  ", row.label);
            let remaining = width.saturating_sub(prefix.width());
            lines.push(Line::from(vec![
                Span::styled(prefix, label_style()),
                Span::raw(theme::clip_cells(&row.value, remaining)),
            ]));
        }
    } else {
        lines.push(Line::styled(
            "  # show technical references",
            theme::muted(),
        ));
    }
    lines
}
