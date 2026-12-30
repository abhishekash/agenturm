//! Ratatui rendering for the evidence review inbox. The default view is a
//! compact run queue: one row per run, one plain-language reason and one next
//! action. Technical references and capture details stay behind `#`.

use agenturm_kernel::exception_candidates::ExceptionCategory;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::InboxPresentation;
use super::model::{InboxItem, category_label, evidence_line};
use super::state::{InboxFilter, InboxState, InboxView};
use crate::components;
use crate::{heading_style, label_style, surface, theme};

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
/// Below this width the queue stays a single full-height list. The selected
/// run's detail is one Enter away instead of consuming half of a small screen.
const HORIZONTAL_MIN_WIDTH: u16 = 110;

pub(super) fn queue_capacity_items(width: u16, height: u16, notice: bool) -> usize {
    if width < MIN_WIDTH || height < MIN_HEIGHT {
        return 1;
    }
    let chrome = 3 + u16::from(notice);
    let list_height = height.saturating_sub(chrome);
    let inner_lines = usize::from(list_height.saturating_sub(2));
    (inner_lines / 2).max(1)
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
    let filters = Rect::new(area.x, area.y + 1, area.width, 1);
    let footer = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    draw_header(frame, header, state);
    draw_filter_bar(frame, filters, state);
    draw_footer(frame, footer, state);

    let notice = state.notice_line();
    let notice_height = u16::from(notice.is_some());
    if let Some(notice) = notice {
        let row = Rect::new(area.x, area.y + 2, area.width, 1);
        let text = theme::clip_cells(&notice, usize::from(area.width));
        frame.render_widget(Paragraph::new(text).style(theme::muted()), row);
    }
    let body = Rect::new(
        area.x,
        area.y + 2 + notice_height,
        area.width,
        area.height.saturating_sub(3 + notice_height),
    );
    match state.view() {
        InboxView::Queue => draw_queue(frame, body, state),
        InboxView::Inspector => draw_inspector(frame, body, state),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, state: &InboxState) {
    let brand = " Agenturm · Review";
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

fn draw_filter_bar(frame: &mut Frame, area: Rect, state: &InboxState) {
    let counts = state.queue().counts();
    let entries = [
        (InboxFilter::All, counts.total()),
        (InboxFilter::NeedsResponse, counts.needs_response),
        (InboxFilter::ReadyForReview, counts.ready_for_review),
        (InboxFilter::Working, counts.working),
        (
            InboxFilter::CollectionAttention,
            counts.collection_attention,
        ),
    ];
    let mut spans = Vec::with_capacity(entries.len() * 2);
    for (index, (filter, count)) in entries.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" · ", theme::muted()));
        }
        spans.push(components::tab(
            format!("{} {count}", filter.label()),
            state.filter() == filter,
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &InboxState) {
    let pairs: &[(&str, &str)] = match state.view() {
        InboxView::Queue => &[
            ("Esc", "Agents"),
            ("↑↓", "move"),
            ("Enter", "open"),
            ("f", "filter"),
            ("R", "reload"),
        ],
        InboxView::Inspector => &[
            ("Esc", "back"),
            ("↑↓", "run"),
            ("Enter", "activate"),
            ("#", "notes"),
            ("PgUp/PgDn", "read"),
        ],
    };
    let line = components::hints(area, pairs, |_, _| {});
    frame.render_widget(Paragraph::new(line).style(theme::footer()), area);
}

fn draw_queue(frame: &mut Frame, body: Rect, state: &InboxState) {
    if body.width >= HORIZONTAL_MIN_WIDTH {
        let [left, right] = components::columns(frame, body, Constraint::Percentage(58));
        draw_list(frame, left, state);
        draw_summary(frame, right, state);
    } else {
        draw_list(frame, body, state);
    }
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
    let title = format!(" Runs · {} ", state.visible_ids().len());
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
    let selected_style = components::rich_selection();
    let mut lines = Vec::new();
    for id in visible.iter().skip(start) {
        if lines.len() + 2 > height {
            break;
        }
        let Some(item) = state.queue().item(id) else {
            continue;
        };
        let selected = state.selected_id() == Some(id);
        let marker = if selected { "› " } else { "  " };
        let status = category_label(item.category);
        let left_width = width.saturating_sub(status.width() + 1);
        let task = theme::clip_cells(&format!("{marker}{}", item.task), left_width);
        let padding = " ".repeat(left_width.saturating_sub(task.width()) + 1);
        let title_style = if selected {
            selected_style
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        let status_style = if selected {
            selected_style
        } else {
            category_style(item.category)
        };
        lines.push(Line::from(vec![
            Span::styled(task, title_style),
            Span::raw(padding),
            Span::styled(status.to_owned(), status_style),
        ]));
        let meta = match (item.owner.is_empty(), item.reason.is_empty()) {
            (true, true) => String::new(),
            (true, false) => item.reason.clone(),
            (false, true) => item.owner.clone(),
            (false, false) => format!("{} · {}", item.owner, item.reason),
        };
        let meta = theme::clip_cells(&format!("  {meta}"), width);
        lines.push(Line::styled(
            meta,
            if selected {
                selected_style
            } else {
                theme::muted()
            },
        ));
    }
    lines
}

fn category_style(category: ExceptionCategory) -> Style {
    match category {
        ExceptionCategory::Working => theme::status("working"),
        ExceptionCategory::NeedsResponse => theme::status("needs you"),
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
    let mut lines = vec![Line::styled(
        theme::clip_cells(&item.task, width),
        heading_style(),
    )];
    if !item.owner.is_empty() {
        lines.push(Line::styled(
            theme::clip_cells(&item.owner, width),
            theme::muted(),
        ));
    }
    for line in theme::wrap_cells(&item.reason, width).into_iter().take(2) {
        lines.push(Line::styled(line, Style::default()));
    }
    for line in theme::wrap_cells(&format!("Next  {}", item.action.label), width) {
        if lines.len() >= height.saturating_sub(1) {
            break;
        }
        lines.push(Line::styled(line, Style::default()));
    }
    if lines.len() < height {
        lines.push(Line::styled(
            theme::clip_cells(&format!("At    {}", item.human_time), width),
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
    let mut lines = vec![Line::styled(
        theme::clip_cells(&item.task, width),
        heading_style(),
    )];
    if !item.owner.is_empty() {
        lines.push(Line::styled(
            theme::clip_cells(&item.owner, width),
            theme::muted(),
        ));
    }
    for line in theme::wrap_cells(&item.reason, width) {
        lines.push(Line::styled(line, Style::default()));
    }
    lines.push(Line::from(vec![
        Span::styled("Next action  ", label_style()),
        Span::raw(theme::clip_cells(
            &item.action.label,
            width.saturating_sub(13),
        )),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Recorded  ", label_style()),
        Span::raw(theme::clip_cells(
            &item.human_time,
            width.saturating_sub(10),
        )),
    ]));
    if let Some(route_note) = item.route_note {
        for line in theme::wrap_cells(&format!("Route  {route_note}"), width) {
            lines.push(Line::styled(line, theme::muted()));
        }
    }
    lines.push(Line::styled("Evidence", heading_style()));
    if item.evidence.is_empty() {
        lines.push(Line::styled(
            "  No retained evidence references for this run.",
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
        if !item.notes.is_empty() {
            lines.push(Line::styled("Notes", heading_style()));
            for note in &item.notes {
                for line in theme::wrap_cells(&format!("  {note}"), width) {
                    lines.push(Line::styled(line, theme::muted()));
                }
            }
        }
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
            "  # show notes and references",
            theme::muted(),
        ));
    }
    lines
}
