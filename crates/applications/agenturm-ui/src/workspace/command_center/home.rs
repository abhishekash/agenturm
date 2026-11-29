//! Attention-first Home. Selection and pointer targets share HomeSections' row order.
use super::{HomeRow, HomeSections, RequestCoverage, fallback_name, project, request_label};
use crate::workspace::navigation::{Pointer, Target};
use crate::workspace::{AgentList, Frame, RequestEntry, age};
use crate::{selection_style, surface, theme, visible_text};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use unicode_width::UnicodeWidthStr;

pub(in crate::workspace) struct Presentation<'a> {
    pub(in crate::workspace) agents: &'a AgentList,
    pub(in crate::workspace) sections: &'a HomeSections,
    pub(in crate::workspace) selected: usize,
    pub(in crate::workspace) offset: &'a mut usize,
    /// The caller's human-readable live/archive status, not a source key.
    pub(in crate::workspace) source: &'a str,
    pub(in crate::workspace) message: Option<&'a str>,
}

pub(in crate::workspace) fn request_action(request: &RequestEntry) -> String {
    let label = request_label(request);
    match (label.as_str(), command(request)) {
        ("Approval requested", Some(command)) => format!("Approve {}", visible_text(command)),
        _ => label,
    }
}

fn command(request: &RequestEntry) -> Option<&str> {
    request
        .command
        .as_deref()
        .filter(|value| !value.trim().is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    NeedsYou,
    ForReview,
    Working,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::ForReview => "For review",
            Self::Working => "Working",
        }
    }
}

pub(in crate::workspace) fn draw(
    frame: &mut Frame,
    presentation: Presentation<'_>,
    pointer: &mut Pointer,
) {
    let full = frame.area();
    if full.width < 60 || full.height < 18 {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    let Presentation {
        agents,
        sections,
        selected,
        offset,
        source,
        message,
    } = presentation;
    let palette = theme::palette();
    frame.render_widget(Block::default().style(surface(palette.canvas)), full);
    let header = line_at(full, 0);
    let brand = super::brand_line("  Agents");
    let [identity, source_area] = Layout::horizontal([
        Constraint::Length(brand.width() as u16),
        Constraint::Fill(1),
    ])
    .areas(header);
    let source = theme::clip_cells(source, usize::from(source_area.width.saturating_sub(1)));
    frame.render_widget(Paragraph::new(brand), identity);
    frame.render_widget(
        Paragraph::new(source).right_aligned().style(theme::muted()),
        source_area,
    );

    let footer = line_at(full, full.height - 1);
    let body = Rect::new(full.x, full.y + 1, full.width, full.height - 2);
    let wide = full.width >= 120 && full.height >= 32;
    let list_width = if wide {
        65 + (full.width - 120) / 2
    } else {
        full.width
    };
    let list = Rect::new(body.x, body.y, list_width, body.height);
    let controls = if sections.rows().next().is_some() {
        " ↑↓ move  Enter inspect  "
    } else {
        " "
    };
    let palette_hint = Span::raw(": palette");
    let help_hint = Span::raw("? help");
    let palette_x = footer.x + controls.width() as u16;
    pointer.span(
        footer,
        palette_x,
        &palette_hint,
        Target::Key(crate::KeyCode::Char(':')),
    );
    pointer.span(
        footer,
        palette_x + palette_hint.width() as u16 + 2,
        &help_hint,
        Target::Key(crate::KeyCode::F(1)),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(controls),
            palette_hint,
            Span::raw("  "),
            help_hint,
        ]))
        .style(theme::footer()),
        footer,
    );

    let coverage = match sections.request_coverage {
        RequestCoverage::Checking => Some("Checking requests"),
        RequestCoverage::Incomplete => Some("Request history incomplete"),
        RequestCoverage::Known if sections.needs_you.is_empty() => Some("No open requests"),
        RequestCoverage::EmptyCatalog => Some("No sessions discovered"),
        RequestCoverage::Known => None,
    };
    let notice = message.or_else(|| agents.catalog.as_ref()?.notice.as_deref());
    let top_coverage = sections.needs_you.is_empty() && coverage.is_some();
    if let Some(coverage) = coverage {
        let row = if top_coverage {
            0
        } else {
            list.height - 1 - u16::from(notice.is_some())
        };
        draw_text(frame, line_at(list, row), coverage, theme::muted());
    }
    if let Some(notice) = notice {
        draw_text(
            frame,
            line_at(list, list.height - 1),
            notice,
            theme::muted(),
        );
    }
    let content = Rect::new(
        list.x,
        list.y + u16::from(top_coverage),
        list.width,
        list.height - u16::from(coverage.is_some()) - u16::from(notice.is_some()),
    );

    let rows = sections
        .needs_you
        .iter()
        .map(|row| (Group::NeedsYou, *row))
        .chain(
            sections
                .for_review
                .iter()
                .map(|row| (Group::ForReview, *row)),
        )
        .chain(sections.working.iter().map(|row| (Group::Working, *row)))
        .collect::<Vec<_>>();
    let selected = selected.min(rows.len().saturating_sub(1));
    *offset = (*offset).min(selected);
    // Each entry occupies two rows; the first group adds one heading, and
    // each change of group adds a blank and a heading. Scroll in whole entries.
    if let Some(through_selection) = rows.get(*offset..=selected) {
        let mut height = 1
            + 2 * through_selection.len()
            + 2 * through_selection
                .windows(2)
                .filter(|pair| pair[0].0 != pair[1].0)
                .count();
        while height > usize::from(content.height) && *offset < selected {
            height -= 2 + 2 * usize::from(rows[*offset].0 != rows[*offset + 1].0);
            *offset += 1;
        }
    }
    let mut y = 0;
    let mut previous = None;
    for (index, &(group, row)) in rows.iter().enumerate().skip(*offset) {
        let heading_height = if previous == Some(group) {
            0
        } else if previous.is_none() {
            1
        } else {
            2
        };
        if y + heading_height + 2 > content.height {
            break;
        }
        if heading_height > 0 {
            draw_text(
                frame,
                line_at(content, y + heading_height - 1),
                group.label(),
                if group == Group::NeedsYou {
                    theme::status("Needs you")
                } else {
                    theme::foreground(palette.text)
                }
                .add_modifier(Modifier::BOLD),
            );
            y += heading_height;
        }
        previous = Some(group);
        if let Some(entry) = Entry::new(agents, row) {
            let area = Rect::new(content.x, content.y + y, content.width, 2);
            let target = match row {
                HomeRow::Request { .. } => Target::HomeRequest(index),
                HomeRow::MoreRequests => Target::HomeMore(index),
                _ => Target::HomeTask(index),
            };
            pointer.add(area, target);
            draw_entry(frame, area, &entry, index == selected);
        }
        y += 2;
    }
    if wide
        && let Some(entry) = rows
            .get(selected)
            .and_then(|&(_, row)| Entry::new(agents, row))
    {
        let divider = Rect::new(list.right(), body.y, 1, body.height);
        frame.render_widget(
            Paragraph::new(vec![Line::from("│"); usize::from(divider.height)])
                .style(theme::foreground(palette.border_subtle)),
            divider,
        );
        let preview = Rect::new(
            divider.right() + 1,
            body.y,
            full.width - list.width - 2,
            body.height,
        );
        draw_preview(frame, preview, &entry);
    }
}

struct Entry<'a> {
    kind: &'static str,
    project: Option<&'a str>,
    provider: &'a str,
    title: String,
    action: String,
    age: String,
    request: Option<&'a RequestEntry>,
}

impl<'a> Entry<'a> {
    fn new(agents: &'a AgentList, row: HomeRow) -> Option<Self> {
        if row == HomeRow::MoreRequests {
            return Some(Self {
                kind: "page",
                project: None,
                provider: "",
                title: "Load the next request page at this snapshot".into(),
                action: "More requests".into(),
                age: String::new(),
                request: None,
            });
        }
        let sessions = &agents.catalog.as_ref()?.sessions;
        let session = sessions.get(row.session()?)?;
        let (kind, request, timestamp, action) = match row {
            HomeRow::MoreRequests => unreachable!(),
            HomeRow::Request { request, .. } => {
                let request = session.pending_requests.get(request)?;
                (
                    "request",
                    Some(request),
                    request.timestamp,
                    request_action(request),
                )
            }
            HomeRow::Review { .. } => {
                let review = session.home_evidence.review.as_ref()?;
                let action = match review
                    .turn
                    .lifecycle
                    .as_ref()
                    .map(|(state, _)| state.as_str())
                {
                    Some("completed" | "ended" | "succeeded") => "Turn completed".into(),
                    Some("error") => "Run failed".into(),
                    Some(state) => super::outcome_label(state)
                        .unwrap_or("Ready for review")
                        .into(),
                    None => "Ready for review".into(),
                };
                (
                    "review",
                    None,
                    review.changed_at_unix_ns,
                    review
                        .summary
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or(action),
                )
            }
            HomeRow::Working { .. } => (
                "session",
                None,
                session.home_evidence.working_at_unix_ns?,
                session
                    .native_context
                    .as_deref()
                    .and_then(|context| context.last_activity.as_deref())
                    .filter(|activity| !activity.trim().is_empty())
                    .unwrap_or("Work in progress")
                    .into(),
            ),
        };
        let owner = match request {
            Some(request) if request.owner.worker != session.worker_id => {
                sessions.iter().find(|row| {
                    row.harness_id == request.owner.source
                        && row.session_id == request.owner.session
                        && row.worker_id == request.owner.worker
                })
            }
            _ => Some(session),
        };
        let provider = owner.unwrap_or(session).provider_label();
        let title = owner.map_or_else(
            || {
                fallback_name(
                    provider,
                    request.is_some_and(|request| request.owner.worker.is_some()),
                )
            },
            |owner| agents.catalog_labels.session_name(owner).into_owned(),
        );
        let age = age(timestamp);
        Some(Self {
            kind,
            title,
            provider,
            action,
            request,
            age: age.strip_suffix(" ago").unwrap_or(&age).into(),
            project: owner.filter(|row| row.project_origin.is_some()).map(|row| {
                let path = project(row);
                agents
                    .catalog_labels
                    .projects
                    .get(path)
                    .map_or(path, String::as_str)
            }),
        })
    }
}

fn owner_line(project: Option<&str>, provider: &str) -> String {
    project.map_or_else(
        || provider.to_owned(),
        |project| format!("{project} · {provider}"),
    )
}

fn metadata(entry: &Entry<'_>, width: usize) -> String {
    if entry.kind == "page" {
        return theme::clip_cells(&entry.title, width);
    }
    let tail = format!("{} · {}", entry.provider, entry.title);
    let Some(project) = entry.project else {
        return theme::clip_cells(&tail, width);
    };
    let tail_width = tail.as_str().width();
    if project.width() + 3 + tail_width <= width {
        return theme::clip_cells(&format!("{project} · {tail}"), width);
    }
    let budget = width.saturating_sub(tail_width + 3);
    if budget >= 2 {
        format!("{} · {tail}", theme::clip_cells(project, budget))
    } else {
        theme::clip_cells(&tail, width)
    }
}

fn draw_entry(frame: &mut Frame, area: Rect, entry: &Entry<'_>, focused: bool) {
    let style = if focused {
        selection_style()
    } else {
        Style::default()
    };
    let secondary = if focused {
        Style::default()
    } else {
        theme::muted()
    };
    let width = usize::from(area.width);
    let age_width = entry.age.as_str().width();
    let action = theme::clip_cells(&entry.action, width - age_width - 4);
    let pad = width - 2 - action.as_str().width() - age_width;
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::raw(if focused { "› " } else { "  " }),
                Span::styled(action, Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(" ".repeat(pad)),
                Span::styled(&entry.age, secondary),
            ]),
            Line::styled(format!("  {}", metadata(entry, width - 2)), secondary),
        ])
        .style(style),
        area,
    );
}

fn draw_preview(frame: &mut Frame, area: Rect, entry: &Entry<'_>) {
    let width = usize::from(area.width);
    let mut lines = vec![Line::styled(
        format!("Selected {}", entry.kind),
        theme::muted(),
    )];
    lines.extend(
        theme::wrap_cells(&entry.title, width)
            .into_iter()
            .map(|part| {
                Line::styled(
                    part,
                    theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
                )
            }),
    );
    lines.extend(
        theme::wrap_cells(&owner_line(entry.project, entry.provider), width)
            .into_iter()
            .map(|part| Line::styled(part, theme::muted())),
    );
    lines.push(Line::default());
    if let Some(request) = entry.request {
        if let Some(command) = command(request) {
            preview_fact(&mut lines, width, "Command", &visible_text(command));
        }
        preview_fact(&mut lines, width, "Request", &request_label(request));
        preview_fact(&mut lines, width, "Status", "Awaiting response");
    } else {
        preview_fact(&mut lines, width, "Activity", &entry.action);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn preview_fact(lines: &mut Vec<Line<'static>>, width: usize, label: &str, value: &str) {
    let prefix = 11;
    for (i, part) in theme::wrap_cells(value, width - prefix)
        .into_iter()
        .enumerate()
    {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<prefix$}", if i == 0 { label } else { "" }),
                theme::muted(),
            ),
            Span::raw(part),
        ]));
    }
}

fn line_at(area: Rect, row: u16) -> Rect {
    Rect::new(area.x, area.y + row, area.width, 1)
}

fn draw_text(frame: &mut Frame, area: Rect, text: &str, style: Style) {
    frame.render_widget(
        Paragraph::new(theme::clip_cells(text, usize::from(area.width))).style(style),
        area,
    );
}
