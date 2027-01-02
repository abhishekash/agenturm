//! Outcome-first Agents surface.
//!
//! The list consumes the shared [`crate::outcome`] contract: one
//! `agent_outcome` row per recorded session, ranked actionable-first and
//! grouped into Needs attention / Working / Completed. Delegated workers stay
//! nested under their parent while remaining independently selectable. No
//! conversation body or ambient state is read here.

use super::*;
use crate::outcome::{self, AgentCondition, AgentOutcome, OutcomeCounts, OutcomeIdentity};
use crate::workspace::navigation::{Pointer, Target};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Section {
    NeedsAttention,
    Working,
    Completed,
}

impl Section {
    fn of(condition: AgentCondition) -> Self {
        match condition {
            AgentCondition::NeedsAttention => Self::NeedsAttention,
            AgentCondition::Working => Self::Working,
            AgentCondition::Completed | AgentCondition::Other => Self::Completed,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::NeedsAttention => "NEEDS ATTENTION",
            Self::Working => "WORKING",
            Self::Completed => "COMPLETED",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::NeedsAttention => 0,
            Self::Working => 1,
            Self::Completed => 2,
        }
    }
}

const SECTIONS: [Section; 3] = [
    Section::NeedsAttention,
    Section::Working,
    Section::Completed,
];

/// Rebuild the visible outcome list and counts from the current catalog.
/// Ordering is computed only here, not on selection movement or resize, so
/// keyboard navigation walks a frozen list until the underlying data or a
/// filter changes.
pub(super) fn rebuild(agents: &mut AgentList, identity: Option<&OutcomeIdentity>) {
    agents.wheel_scrolling = false;
    let previous = agents.selection.selected().unwrap_or_default();
    let Some(catalog) = agents.catalog.as_ref() else {
        agents.outcome_rows.clear();
        agents.outcome_counts = OutcomeCounts::default();
        agents.visible.clear();
        agents.lost_selection = identity.is_some();
        agents.selection.select(None);
        return;
    };
    let outcomes: Vec<AgentOutcome> = catalog
        .sessions
        .iter()
        .map(outcome::agent_outcome)
        .collect();
    let query = agents.search.trim().to_lowercase();
    let base: Vec<usize> = catalog
        .sessions
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            (agents.in_identity_scope(row)
                && agents.matches_search(row, &query)
                && agents
                    .time_scope
                    .accepts(row.updated_at_unix_ns, &catalog.local_day)
                && (!agents.failed_runs_only || failed_or_interrupted_run(row)))
            .then_some(index)
        })
        .collect();
    let base_outcomes: Vec<AgentOutcome> =
        base.iter().map(|&index| outcomes[index].clone()).collect();
    let counts = outcome::counts(&base_outcomes);
    let matching: Vec<usize> = base
        .iter()
        .copied()
        .filter(|&index| agents.filter.accepts(&catalog.sessions[index]))
        .collect();
    let visible = build_visible(
        &catalog.sessions,
        &outcomes,
        &matching,
        agents.flat,
        &agents.collapsed,
    );
    let selected = identity.and_then(|wanted| {
        visible.iter().position(|item| {
            let row = &catalog.sessions[item.index];
            row.harness_id == wanted.source_id
                && row.session_id == wanted.session_id
                && wanted
                    .worker_id
                    .as_ref()
                    .is_none_or(|worker| row.worker_id.as_ref() == Some(worker))
        })
    });
    let lost_selection = identity.is_some() && selected.is_none();
    let selected = selected.unwrap_or_else(|| previous.min(visible.len().saturating_sub(1)));

    agents.outcome_rows = outcomes;
    agents.outcome_counts = counts;
    agents.visible = visible;
    agents.show_more_selected = false;
    agents.lost_selection = lost_selection;
    agents
        .selection
        .select((!agents.visible.is_empty()).then_some(selected));
}

fn build_visible(
    sessions: &[RecordedSession],
    outcomes: &[AgentOutcome],
    matching: &[usize],
    flat: bool,
    collapsed: &BTreeSet<(String, String)>,
) -> Vec<AgentRow> {
    let mut visible = Vec::new();
    let identities = family_owners(sessions);
    for section in SECTIONS {
        let subset: Vec<usize> = matching
            .iter()
            .copied()
            .filter(|&index| Section::of(outcomes[index].condition) == section)
            .collect();
        if subset.is_empty() {
            continue;
        }
        let subset_set: BTreeSet<usize> = subset.iter().copied().collect();
        let mut ranked_outcomes: Vec<AgentOutcome> = subset
            .iter()
            .map(|&index| outcomes[index].clone())
            .collect();
        outcome::rank_outcomes(&mut ranked_outcomes);
        let by_identity: BTreeMap<OutcomeIdentity, usize> = subset
            .iter()
            .map(|&index| (outcomes[index].identity.clone(), index))
            .collect();
        let ranked: Vec<usize> = ranked_outcomes
            .iter()
            .filter_map(|row| by_identity.get(&row.identity).copied())
            .collect();
        if flat {
            visible.extend(ranked.into_iter().map(|index| AgentRow {
                index,
                depth: 0,
                has_children: false,
                status_rank: section.rank(),
            }));
            continue;
        }
        let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut roots = Vec::new();
        for &index in &ranked {
            let row = &sessions[index];
            let parent = (row.relationship_kind == Some(RelationshipKind::Delegated))
                .then_some(row.parent_session_id.as_deref())
                .flatten()
                .and_then(|parent_id| {
                    identities
                        .get(&(source_family(&row.harness_id), parent_id))
                        .copied()
                        .flatten()
                })
                .filter(|parent| *parent != index && subset_set.contains(parent));
            match parent {
                Some(parent) => children.entry(parent).or_default().push(index),
                None => roots.push(index),
            }
        }
        let mut visited = BTreeSet::new();
        for root in roots {
            walk_rows(
                root,
                0,
                sessions,
                outcomes,
                &children,
                collapsed,
                &mut visible,
                &mut visited,
            );
        }
        // Cycles and orphaned descendants have no root above; keep them
        // selectable as standalone rows instead of hiding them.
        for &index in &ranked {
            if !visited.contains(&index) {
                walk_rows(
                    index,
                    0,
                    sessions,
                    outcomes,
                    &children,
                    collapsed,
                    &mut visible,
                    &mut visited,
                );
            }
        }
    }
    visible
}

#[allow(clippy::too_many_arguments)]
fn walk_rows(
    index: usize,
    depth: usize,
    sessions: &[RecordedSession],
    outcomes: &[AgentOutcome],
    children: &BTreeMap<usize, Vec<usize>>,
    collapsed: &BTreeSet<(String, String)>,
    visible: &mut Vec<AgentRow>,
    visited: &mut BTreeSet<usize>,
) {
    if !visited.insert(index) {
        return;
    }
    let kids = children.get(&index);
    let has_children = kids.is_some_and(|kids| !kids.is_empty());
    visible.push(AgentRow {
        index,
        depth,
        has_children,
        status_rank: Section::of(outcomes[index].condition).rank(),
    });
    let Some(kids) = kids else { return };
    let hidden = collapsed.contains(&(
        sessions[index].harness_id.clone(),
        sessions[index].session_id.clone(),
    ));
    if hidden {
        for &child in kids {
            mark_subtree(child, children, visited);
        }
        return;
    }
    for &child in kids {
        walk_rows(
            child,
            depth + 1,
            sessions,
            outcomes,
            children,
            collapsed,
            visible,
            visited,
        );
    }
}

fn mark_subtree(
    index: usize,
    children: &BTreeMap<usize, Vec<usize>>,
    visited: &mut BTreeSet<usize>,
) {
    if !visited.insert(index) {
        return;
    }
    if let Some(kids) = children.get(&index) {
        for &child in kids {
            mark_subtree(child, children, visited);
        }
    }
}

fn has_more(agents: &AgentList) -> bool {
    agents
        .catalog
        .as_ref()
        .is_some_and(|catalog| catalog.older.is_some() && !catalog.sessions.is_empty())
}

fn total_lines(agents: &AgentList) -> usize {
    let mut total = 0usize;
    let mut previous_section = None;
    for item in &agents.visible {
        let Some(outcome) = agents.outcome_rows.get(item.index) else {
            continue;
        };
        let section = Section::of(outcome.condition);
        if previous_section != Some(section) {
            total += 1;
            previous_section = Some(section);
        }
        total += 2;
    }
    if has_more(agents) {
        total += 1;
    }
    total
}

pub(super) fn last_offset(agents: &AgentList, capacity: u16) -> usize {
    total_lines(agents).saturating_sub(usize::from(capacity))
}

fn detail_text(outcome: &AgentOutcome) -> String {
    let generic = [
        "No outcome recorded",
        "Work in progress · no recent activity recorded",
    ];
    let clean = |text: &str| -> Option<String> {
        super::review::plain_metadata(text).filter(|text| !generic.contains(&text.as_str()))
    };
    if outcome.condition == AgentCondition::NeedsAttention {
        let failures: Vec<String> = outcome
            .observed
            .failures
            .iter()
            .filter_map(|line| clean(line))
            .collect();
        if !failures.is_empty() {
            return failures.join(" · ");
        }
        if let Some(detail) = clean(outcome.detail.trim()) {
            return detail;
        }
        if let Some(reason) = outcome.attention_reason.as_deref().and_then(clean) {
            return reason;
        }
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(detail) = clean(outcome.detail.trim()) {
        parts.push(detail);
    }
    for line in outcome.observed.lines() {
        let Some(line) = clean(&line) else {
            continue;
        };
        if parts
            .iter()
            .any(|part| part.eq_ignore_ascii_case(&line) || part.contains(&line))
        {
            continue;
        }
        parts.push(line);
        if parts.len() >= 3 {
            break;
        }
    }
    if parts.is_empty() {
        let raw_detail = outcome.detail.trim();
        let has_detail = !raw_detail.is_empty() && !generic.contains(&raw_detail);
        let has_observed = outcome
            .observed
            .lines()
            .iter()
            .any(|line| !generic.contains(&line.trim()));
        if has_detail || has_observed {
            "Outcome details unavailable".into()
        } else {
            "No outcome recorded".into()
        }
    } else {
        parts.join(" · ")
    }
}

fn outcome_status_style(outcome: &AgentOutcome) -> Style {
    match outcome.condition {
        AgentCondition::NeedsAttention => match outcome.status_label.as_str() {
            "Failed" | "Error" | "Blocked" => theme::status("Failed"),
            "Interrupted" => theme::status("Interrupted"),
            _ => theme::status("Needs you"),
        },
        AgentCondition::Working => theme::status("Working"),
        AgentCondition::Completed => {
            if outcome.reviewed {
                theme::muted()
            } else {
                theme::status("Completed")
            }
        }
        AgentCondition::Other => theme::muted(),
    }
}

fn row_lines(
    agents: &AgentList,
    row: &RecordedSession,
    outcome: &AgentOutcome,
    depth: usize,
    has_children: bool,
    selected: bool,
    width: usize,
) -> [Line<'static>; 2] {
    let width = width.max(1);
    let base_style = if selected {
        selection_style()
    } else {
        surface(theme::palette().surface)
    };
    let marker = if selected { "› " } else { "  " };
    let indent = "  ".repeat(depth.min(6));
    let collapsed = agents
        .collapsed
        .contains(&(row.harness_id.clone(), row.session_id.clone()));
    let toggle = if has_children {
        if collapsed { "▸ " } else { "▾ " }
    } else {
        ""
    };
    let title = if depth > 0 {
        outcome.title.clone()
    } else {
        agents.catalog_labels.session_name(row).into_owned()
    };
    let title = visible_text(title.trim());
    let left_full = format!("{marker}{indent}{toggle}{title}");

    let status_full = visible_text(outcome.status_label.trim());
    let status_budget = width.saturating_sub(2).max(1);
    let status = theme::clip_cells(&status_full, status_budget);
    let status_width = Span::raw(status.as_str()).width();
    let left_budget = width.saturating_sub(status_width + usize::from(status_width > 0));
    let left = theme::clip_cells(&left_full, left_budget);
    let left_width = Span::raw(left.as_str()).width();
    let gap = width.saturating_sub(left_width + status_width);
    let left_style = if selected {
        base_style.add_modifier(Modifier::BOLD)
    } else {
        heading_style()
    };
    let status_style = if selected {
        base_style
    } else {
        outcome_status_style(outcome)
    };
    let line_one = Line::from(vec![
        Span::styled(left, left_style),
        Span::styled(" ".repeat(gap), base_style),
        Span::styled(status, status_style),
    ]);

    let detail_prefix = format!("  {indent}");
    let prefix_width = Span::raw(detail_prefix.as_str()).width();
    let detail_budget = width.saturating_sub(prefix_width);
    let mut detail_source = detail_text(outcome);
    if super::has_opaque_reference(&detail_source) {
        detail_source = "Outcome details unavailable".into();
    }
    let detail = theme::clip_cells(&visible_text(&detail_source), detail_budget);
    let detail_style = if selected { base_style } else { theme::muted() };
    let line_two = Line::styled(format!("{detail_prefix}{detail}"), detail_style);
    [line_one, line_two]
}

fn section_line(section: Section, width: usize) -> Line<'static> {
    let style = match section {
        Section::NeedsAttention => theme::status("Needs you").add_modifier(Modifier::BOLD),
        Section::Working => heading_style(),
        Section::Completed => theme::muted().add_modifier(Modifier::BOLD),
    };
    Line::styled(
        theme::clip_cells(&format!(" {}", section.label()), width),
        style,
    )
}

struct FilterChip {
    text: String,
    target: Target,
    active: bool,
}

fn filter_chips(agents: &AgentList, with_counts: bool) -> Vec<FilterChip> {
    let counts = agents.outcome_counts;
    let known = agents.catalog.is_some();
    let mut chips = Vec::new();
    for filter in Filter::PRIMARY {
        let count = match filter {
            Filter::All => counts.all,
            Filter::Attention => counts.needs_attention,
            Filter::Active => counts.working,
            Filter::Finished => counts.completed,
            Filter::Inactive | Filter::ToReview => 0,
        };
        let count = if known {
            count.to_string()
        } else {
            "—".to_owned()
        };
        let label = filter.label();
        let text = match (agents.filter == filter, with_counts) {
            (true, true) => format!("[{label} {count}]"),
            (true, false) => format!("[{label}]"),
            (false, true) => format!("{label} {count}"),
            (false, false) => label.to_owned(),
        };
        chips.push(FilterChip {
            text,
            target: Target::Filter(filter),
            active: agents.filter == filter,
        });
    }
    chips
}

fn draw_filters(frame: &mut Frame, area: Rect, agents: &AgentList, pointer: &mut Pointer) {
    let search = "/ Search";
    let sep = " | ";
    let sep_width = Span::raw(sep).width();
    let fits = |chips: &[FilterChip]| {
        let chips_width: usize = chips
            .iter()
            .map(|chip| Span::raw(chip.text.as_str()).width())
            .sum::<usize>()
            + sep_width * chips.len().saturating_sub(1);
        1 + chips_width + sep_width + Span::raw(search).width() <= usize::from(area.width)
    };
    let mut chips = filter_chips(agents, true);
    if !fits(&chips) {
        chips = filter_chips(agents, false);
    }
    let mut spans = vec![Span::raw(" ")];
    let mut x = area.x + 1;
    for (index, chip) in chips.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(sep, theme::muted()));
            x += sep_width as u16;
        }
        let span = if chip.active {
            Span::styled(
                chip.text.clone(),
                theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(chip.text.clone(), theme::foreground(theme::palette().text))
        };
        pointer.span(area, x, &span, chip.target);
        x += span.width() as u16;
        spans.push(span);
    }
    spans.push(Span::styled(sep, theme::muted()));
    x += sep_width as u16;
    let search_span = Span::styled(search, theme::muted());
    pointer.span(area, x, &search_span, Target::Key(KeyCode::Char('/')));
    spans.push(search_span);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(surface(theme::palette().surface)),
        area,
    );
}

fn empty_state(agents: &AgentList, pending: bool) -> Option<&'static str> {
    if !agents.visible.is_empty() {
        return None;
    }
    Some(match agents.catalog.as_ref() {
        None if pending => "Loading session evidence…",
        None => "Session history unavailable · R retry",
        Some(catalog) if catalog.sessions.is_empty() => "No sessions collected yet · R refresh",
        Some(_) if agents.editing && !agents.search.is_empty() => {
            "No sessions match this search · edit or Enter to keep"
        }
        Some(_) if !agents.search.is_empty() => "No sessions match this search · Esc clears search",
        Some(_) if agents.failed_runs_only => {
            "No matching failed/interrupted runs on this page · E clears the run filter"
        }
        Some(_)
            if agents.time_scope == TimeScope::Today
                && agents.filter == Filter::All
                && agents.session_scope.is_none() =>
        {
            "No sessions updated today on this page · O History"
        }
        Some(_) => "No sessions match these filters on this page · A reset",
    })
}

#[cfg(test)]
pub(super) fn draw(
    frame: &mut Frame,
    agents: &mut AgentList,
    pending: bool,
    message: Option<&str>,
    pointer: &mut Pointer,
) {
    let mut scroll = 0;
    draw_with_review(frame, agents, pending, message, pointer, None, &mut scroll);
}

pub(super) fn draw_with_review(
    frame: &mut Frame,
    agents: &mut AgentList,
    pending: bool,
    message: Option<&str>,
    pointer: &mut Pointer,
    conversation: Option<&ConversationPage>,
    preview_scroll: &mut usize,
) {
    let full = frame.area();
    let area = if full.width >= 80 {
        full.inner(ratatui::layout::Margin::new(1, 0))
    } else {
        full
    };
    if area.width < 60 || area.height < 18 {
        frame.render_widget(
            Paragraph::new("Terminal too small · need 60×18 or larger · q quit").centered(),
            area,
        );
        return;
    }
    pointer.clear_frame();
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        area,
    );
    let show_detail = area.width >= 118 && area.height >= 24;
    let status_line = primary_status_line(agents, pending, message, area.width);
    let status_height = u16::from(status_line.is_some());
    let [
        header,
        nav,
        filters,
        search,
        body,
        footer_status,
        footer_hints,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(status_height),
        Constraint::Length(1),
    ])
    .areas(area);

    // Header: AGENTURM identity plus outcome counts, with secondary chrome on wide layouts.
    let right_width = if area.width >= 78 { 10 } else { 0 };
    let [identity, appearance] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(right_width)]).areas(header);
    let counts = agents.outcome_counts;
    let attention_label = if counts.needs_attention == 1 {
        "needs attention"
    } else {
        "need attention"
    };
    let counts_text = if agents.catalog.is_some() {
        format!(
            "  {} {attention_label} · {} working · {} completed",
            counts.needs_attention, counts.working, counts.completed
        )
    } else {
        "  — need attention · — working · — completed".to_owned()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " AGENTURM",
                theme::foreground(theme::palette().primary).add_modifier(Modifier::BOLD),
            ),
            Span::styled(counts_text, theme::muted()),
        ]))
        .style(surface(theme::palette().surface)),
        identity,
    );
    if right_width > 0 {
        let links = [("F2", "Themes")];
        let strip = crate::components::hints(appearance, &links, |_, hit| {
            pointer.add(hit, Target::Key(KeyCode::F(2)));
        });
        frame.render_widget(
            Paragraph::new(strip).style(surface(theme::palette().surface)),
            appearance,
        );
    }

    navigation::view_bar(frame, nav, Destination::Agents, pointer);

    if agents.help {
        pointer.clear_frame();
        frame.render_widget(
            Paragraph::new("F1 / ? opens the scrollable cockpit reference · Esc closes")
                .wrap(Wrap { trim: false })
                .block(panel(" Help ")),
            area,
        );
        return;
    }

    draw_filters(frame, filters, agents, pointer);

    // Search / list summary row.
    let shown = format!("{} shown", agents.visible.len());
    if agents.editing || !agents.search.is_empty() {
        let count_width = shown.cell_width().saturating_add(2).min(search.width);
        let [input, count] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(count_width)])
                .areas(search);
        crate::components::draw_field(
            frame,
            input,
            "/",
            &agents.search,
            "Search agents",
            agents.editing,
        );
        pointer.add(input, Target::Key(KeyCode::Char('/')));
        frame.render_widget(
            Paragraph::new(shown).right_aligned().style(theme::muted()),
            count,
        );
    } else {
        let mut summary = vec![shown];
        if agents.time_scope == TimeScope::Today {
            summary.push("Today".into());
        }
        if agents.failed_runs_only {
            summary.push("Failed/interrupted runs".into());
        }
        if agents.session_scope.is_some() {
            summary.push(if agents.subtree_scope {
                "agent + subtree".into()
            } else {
                "selected agent".into()
            });
        }
        let text = theme::clip_cells(&summary.join(" · "), usize::from(search.width));
        frame.render_widget(Paragraph::new(text).style(theme::muted()), search);
    }

    let (list_area, detail_area) = if show_detail {
        let [list, divider, detail] = Layout::horizontal([
            Constraint::Fill(2),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(body);
        crate::components::seam(frame, divider);
        (list, Some(detail))
    } else {
        (body, None)
    };
    pointer.set_roster(list_area);
    frame.render_widget(
        Block::default().style(surface(theme::palette().surface)),
        list_area,
    );

    struct DrawItem {
        start: usize,
        height: usize,
        kind: DrawItemKind,
    }
    enum DrawItemKind {
        Section(Section),
        Row {
            visible_pos: usize,
            catalog_index: usize,
            depth: usize,
            has_children: bool,
        },
        More,
    }
    let mut items: Vec<DrawItem> = Vec::new();
    let mut line = 0usize;
    let mut previous_section = None;
    for (position, item) in agents.visible.iter().enumerate() {
        let Some(outcome) = agents.outcome_rows.get(item.index) else {
            continue;
        };
        let section = Section::of(outcome.condition);
        if previous_section != Some(section) {
            items.push(DrawItem {
                start: line,
                height: 1,
                kind: DrawItemKind::Section(section),
            });
            line += 1;
            previous_section = Some(section);
        }
        items.push(DrawItem {
            start: line,
            height: 2,
            kind: DrawItemKind::Row {
                visible_pos: position,
                catalog_index: item.index,
                depth: item.depth,
                has_children: item.has_children,
            },
        });
        line += 2;
    }
    if has_more(agents) {
        items.push(DrawItem {
            start: line,
            height: 1,
            kind: DrawItemKind::More,
        });
        line += 1;
    }
    let total_lines = line;
    let capacity = usize::from(list_area.height);
    let max_start = total_lines.saturating_sub(capacity);
    let mut start = agents.display_offset.min(max_start);
    let selected_visible = (!agents.show_more_selected)
        .then(|| agents.selection.selected())
        .flatten();
    let selected_item = items.iter().find(|item| match item.kind {
        DrawItemKind::Row { visible_pos, .. } => Some(visible_pos) == selected_visible,
        DrawItemKind::More => agents.show_more_selected,
        DrawItemKind::Section(..) => false,
    });
    if !agents.wheel_scrolling
        && let Some(item) = selected_item
    {
        if item.start < start {
            start = item.start;
        } else if item.start + item.height > start + capacity {
            start = (item.start + item.height).saturating_sub(capacity);
        }
    }
    start = start.min(max_start);
    agents.display_offset = start;

    if let Some(empty) = empty_state(agents, pending) {
        let (subject, explanation) = empty.split_once(" · ").unwrap_or((empty, ""));
        let title_style = if agents.catalog.is_none() && !pending {
            theme::foreground(theme::palette().error).add_modifier(Modifier::BOLD)
        } else {
            heading_style()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(subject, title_style),
                Line::styled(explanation, theme::muted()),
            ])
            .wrap(Wrap { trim: false }),
            Rect::new(
                list_area.x + 1,
                list_area.y + 1,
                list_area.width.saturating_sub(2),
                list_area.height.saturating_sub(1),
            ),
        );
    }

    for item in &items {
        let item_end = item.start + item.height;
        if item_end <= start {
            continue;
        }
        if item.start >= start + capacity {
            break;
        }
        let visible_start = item.start.max(start);
        let visible_end = item_end.min(start + capacity);
        if visible_end <= visible_start {
            continue;
        }
        let rect = Rect::new(
            list_area.x,
            list_area.y + (visible_start - start) as u16,
            list_area.width,
            (visible_end - visible_start) as u16,
        );
        match item.kind {
            DrawItemKind::Section(section) => {
                frame.render_widget(
                    Paragraph::new(section_line(section, usize::from(list_area.width)))
                        .style(surface(theme::palette().surface)),
                    rect,
                );
            }
            DrawItemKind::More => {
                let style = if agents.show_more_selected {
                    selection_style()
                } else {
                    surface(theme::palette().surface)
                };
                let marker = if agents.show_more_selected {
                    "› "
                } else {
                    "  "
                };
                let text = theme::clip_cells(
                    &format!("{marker}Show more · Enter / ]"),
                    usize::from(list_area.width),
                );
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        text,
                        if agents.show_more_selected {
                            style.add_modifier(Modifier::BOLD)
                        } else {
                            label_style()
                        },
                    ))
                    .style(style),
                    rect,
                );
                pointer.add(rect, Target::Key(keymap::OLDER));
            }
            DrawItemKind::Row {
                visible_pos,
                catalog_index,
                depth,
                has_children,
            } => {
                let Some(row) = agents
                    .catalog
                    .as_ref()
                    .and_then(|catalog| catalog.sessions.get(catalog_index))
                else {
                    continue;
                };
                let Some(outcome) = agents.outcome_rows.get(catalog_index) else {
                    continue;
                };
                let selected = selected_visible == Some(visible_pos);
                let lines = row_lines(
                    agents,
                    row,
                    outcome,
                    depth,
                    has_children,
                    selected,
                    usize::from(list_area.width),
                );
                let offset = visible_start - item.start;
                let visible_lines: Vec<Line<'static>> = lines
                    .into_iter()
                    .skip(offset)
                    .take(visible_end - visible_start)
                    .collect();
                let row_style = if selected {
                    selection_style()
                } else {
                    surface(theme::palette().surface)
                };
                frame.render_widget(Paragraph::new(visible_lines).style(row_style), rect);
                pointer.add(rect, Target::Task(visible_pos));
                if has_children && offset == 0 {
                    let marker_x = list_area.x + 2 + (2 * depth.min(6)) as u16;
                    if marker_x < list_area.right() {
                        pointer.add(
                            Rect::new(marker_x, rect.y, 1, 1),
                            Target::ToggleChildren(visible_pos),
                        );
                    }
                }
            }
        }
    }

    if let Some(detail_area) = detail_area {
        let detail_empty =
            empty_state(agents, pending).map(|state| match agents.catalog.as_ref() {
                None if pending => "Session history is loading.",
                None => "Session history is unavailable. Retry the history read.",
                Some(catalog) if catalog.sessions.is_empty() => {
                    "No sessions have been collected yet."
                }
                Some(_) if !agents.search.is_empty() => "No tasks match this search.",
                Some(_) => state,
            });
        let session = (!agents.show_more_selected)
            .then(|| agents.current())
            .flatten();
        if let Some(session) = session {
            pointer.add(detail_area, Target::Key(KeyCode::Enter));
            draw_review_preview(frame, detail_area, session, conversation, preview_scroll);
        } else {
            if agents.show_more_selected {
                pointer.add(detail_area, Target::Key(keymap::OLDER));
            }
            command_center::draw_selected_detail(
                frame,
                detail_area,
                session,
                detail_empty,
                agents.show_more_selected,
                &agents.catalog_labels,
                pointer,
            );
        }
    }

    let hints: &[(&str, &str)] = if agents.editing {
        &[("Enter / Esc", "keep search"), ("Backspace", "edit")]
    } else if agents.current().is_some() {
        if agents.search.is_empty() {
            &[("Enter", "Review"), ("/", "search"), ("?", "help")]
        } else {
            &[("Esc", "clear search"), ("Enter", "Review"), ("?", "help")]
        }
    } else if !agents.search.is_empty() {
        &[("/", "edit"), ("Esc", "clear search"), ("?", "help")]
    } else {
        &[("/", "search"), ("?", "help")]
    };
    let hints = crate::components::hints(footer_hints, hints, |_, _| {});
    if let Some(status_line) = status_line {
        frame.render_widget(
            Paragraph::new(Line::styled(
                theme::clip_cells(&status_line, usize::from(area.width)),
                theme::muted(),
            )),
            footer_status,
        );
    }
    frame.render_widget(
        Paragraph::new(hints).style(surface(theme::palette().surface)),
        footer_hints,
    );
}

fn suffix_width(suffix: &str) -> u16 {
    u16::try_from(ratatui::text::Span::raw(suffix).width()).unwrap_or(u16::MAX)
}

/// One concise essential status line. Routine scope counts and non-actionable
/// metadata such as "Explicit database · saved history; discovery disabled"
/// stay out of the primary footer; diagnostics remain in help.
fn primary_status_line(
    agents: &AgentList,
    pending: bool,
    message: Option<&str>,
    width: u16,
) -> Option<String> {
    let clip = |text: &str| theme::clip_cells(&visible_text(text), usize::from(width));
    if let Some(message) = message.map(str::trim).filter(|value| !value.is_empty()) {
        let lower = message.to_ascii_lowercase();
        if lower.starts_with("explicit database")
            || lower.contains("saved history; discovery disabled")
        {
            return None;
        }
        let first = visible_text(message.lines().next().unwrap_or(message));
        if first.trim().is_empty() {
            return None;
        }
        let suffix = " · ? details";
        let detail_budget = width.saturating_sub(suffix_width(suffix)).max(1);
        let brief = if agents.paused {
            format!("Paused · p resume · {first}")
        } else if pending {
            format!("Refreshing… · {first}")
        } else {
            first
        };
        let clipped = theme::clip_cells(&brief, usize::from(detail_budget));
        return Some(clip(&format!("{clipped}{suffix}")));
    }
    let mut parts = Vec::new();
    if agents.paused {
        parts.push("Paused · p resume".to_owned());
    } else if pending {
        parts.push(if agents.catalog.is_some() {
            "Refreshing…".to_owned()
        } else {
            "Loading session evidence…".to_owned()
        });
    }
    if has_more(agents) {
        parts.push("More sessions available".to_owned());
    }
    if agents.session_scope.is_some()
        && (agents.subtree_unsupported > 0 || agents.subtree_outside_page > 0)
    {
        parts.push("Partial relationships".to_owned());
    }
    (!parts.is_empty()).then(|| clip(&parts.join(" · ")))
}

fn draw_review_preview(
    frame: &mut Frame,
    area: Rect,
    session: &RecordedSession,
    conversation: Option<&ConversationPage>,
    scroll: &mut usize,
) {
    let block = panel(" Review ");
    let inner = block.inner(area).inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let context = super::review::ReviewContext {
        reply_readable: conversation.is_some_and(|page| {
            page.pending_question.is_none()
                && page.reply.as_ref().is_some_and(|reply| {
                    reply.state == ConversationPartState::Available && reply.excerpt.is_some()
                })
                && page.reply_entry.is_some()
        }),
        reply_truncated: conversation.is_some_and(|page| page.truncated),
        reply_finality: conversation
            .and_then(|page| page.reply.as_ref())
            .and_then(|reply| reply.finality),
        contextual_action: None,
        pending_question: conversation.is_some_and(|page| page.pending_question.is_some()),
    };
    let review = super::review::ReviewView::from_session(session, conversation, &context);
    let rendered = review.draw(frame, inner, *scroll);
    *scroll = rendered.scroll;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn session(id: &str, title: &str, state: &str) -> RecordedSession {
        RecordedSession {
            harness_id: "harness.codex".into(),
            provider_display_name: None,
            session_id: id.into(),
            worker_id: None,
            task_title: Some(title.into()),
            native_context: None,
            project_path: Some("/work/agenturm".into()),
            project_origin: Some(ProjectOrigin::NativeRecordedWorkspace),
            updated_at_unix_ns: 10,
            snapshot_id: 42.into(),
            state: Some(state.into()),
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        }
    }

    fn catalog(sessions: Vec<RecordedSession>) -> SessionCatalog {
        SessionCatalog {
            sessions,
            local_history_file: None,
            older: None,
            request_continuation: None,
            notice: None,
            local_day: 0..0,
        }
    }

    fn agents(sessions: Vec<RecordedSession>) -> AgentList {
        let mut agents = AgentList::default();
        agents.update(catalog(sessions));
        agents
    }

    fn render(agents: &mut AgentList, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    Block::default().style(surface(theme::palette().canvas)),
                    frame.area(),
                );
                draw(
                    frame,
                    agents,
                    false,
                    None,
                    &mut navigation::Pointer::default(),
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn lines(buffer: &Buffer) -> Vec<String> {
        (buffer.area.top()..buffer.area.bottom())
            .map(|y| {
                let mut line = String::new();
                let mut x = buffer.area.left();
                while x < buffer.area.right() {
                    let symbol = buffer[(x, y)].symbol();
                    line.push_str(symbol);
                    x += symbol.cell_width().max(1);
                }
                line
            })
            .collect()
    }

    fn fixture() -> Vec<RecordedSession> {
        let mut failed = session("failed-1", "Refund retry", "failed");
        failed.updated_at_unix_ns = 20;
        failed.reason = Some("duplicate refund assertion".into());
        failed.home_evidence.observed = Some(Box::new(outcome::ObservedOutcome {
            failures: vec!["cargo test failed · duplicate refund assertion".into()],
            ..Default::default()
        }));
        let mut working = session("working-1", "Storage queries", "running");
        working.native_context = Some(Box::new(NativeSessionContext {
            last_activity: Some("Editing storage queries".into()),
            ..NativeSessionContext::default()
        }));
        working.home_evidence.observed = Some(Box::new(outcome::ObservedOutcome {
            changes: vec!["3 files changed".into()],
            ..Default::default()
        }));
        let mut completed = session("completed-1", "Export report", "completed");
        completed.home_evidence.observed = Some(Box::new(outcome::ObservedOutcome {
            changes: vec!["4 files changed".into()],
            checks: vec!["18 tests passed".into()],
            ..Default::default()
        }));
        let mut reviewed = session("reviewed-1", "Old migration", "completed");
        reviewed.reviewed = true;
        let mut approval = session("approval-1", "Deploy staging", "running");
        approval.pending_requests.push(RequestEntry {
            owner: WorkAnchor::from(&approval),
            event_id: "approval-event".into(),
            revision: 1,
            timestamp: 5,
            reason: "Waiting for deployment permission".into(),
            kind: Some(agenturm_kernel::native_review::NativeRequestKind::Approval),
            command: None,
            seen: false,
            proof: RequestProof {
                snapshot_id: approval.snapshot_id,
                history_identity: None,
            },
        });
        vec![completed, failed, working, reviewed, approval]
    }

    #[test]
    fn renders_sections_counts_two_line_rows_and_selection() {
        let mut agents = agents(fixture());
        let buffer = render(&mut agents, 160, 45);
        let text = lines(&buffer).join("\n");
        assert!(text.contains("AGENTURM"), "{text}");
        assert!(text.contains("2 need attention"), "{text}");
        assert!(text.contains("1 working"), "{text}");
        assert!(text.contains("2 completed"), "{text}");
        assert!(text.contains("All"), "{text}");
        assert!(text.contains("| Needs attention"), "{text}");
        assert!(text.contains("| Working"), "{text}");
        assert!(text.contains("| Completed"), "{text}");
        assert!(text.contains("/ Search"), "{text}");
        let needs = text.find("NEEDS ATTENTION").unwrap();
        let working = text.find("WORKING").unwrap();
        let completed = text.find("COMPLETED").unwrap();
        assert!(needs < working && working < completed, "{text}");
        assert!(text.contains("Refund retry"), "{text}");
        assert!(
            text.contains("cargo test failed · duplicate refund assertion"),
            "{text}"
        );
        assert!(text.contains("Storage queries"), "{text}");
        assert!(
            text.contains("Editing storage queries · 3 files changed"),
            "{text}"
        );
        assert!(text.contains("Export report"), "{text}");
        assert!(text.contains("4 files changed · 18 tests passed"), "{text}");
        assert!(text.contains("Old migration"), "{text}");
        assert!(text.contains("› "), "selection marker missing: {text}");
        assert!(text.contains(" Review "), "inspector pane missing: {text}");
        assert!(text.contains("Enter Review"), "footer hints: {text}");
        assert!(!text.contains("Enter inspect"), "stale footer hint: {text}");
        assert!(!text.contains("Explicit database"), "status noise: {text}");
        assert!(text.contains("│"), "split seam missing: {text}");
        // Right-aligned status sits at the list pane's right edge.
        let row = lines(&buffer)
            .into_iter()
            .find(|line| line.contains("Refund retry"))
            .unwrap();
        let list_side = row.split_once('│').map_or(row.as_str(), |(left, _)| left);
        assert!(list_side.trim_end().ends_with("Failed"), "{row:?}");
        assert_eq!(
            agents.current().map(|row| row.session_id.as_str()),
            Some("failed-1")
        );
    }

    #[test]
    fn delegated_workers_stay_grouped_and_independently_selectable() {
        let parent = session("parent-1", "Ship export", "running");
        let mut worker = session("worker-1", "Check fixtures", "running");
        worker.parent_session_id = Some(parent.session_id.clone());
        worker.relationship_kind = Some(RelationshipKind::Delegated);
        worker.worker_id = Some("worker-a".into());
        let mut agents = agents(vec![parent, worker]);
        let ids: Vec<_> = agents
            .visible
            .iter()
            .map(|row| {
                agents.catalog.as_ref().unwrap().sessions[row.index]
                    .session_id
                    .clone()
            })
            .collect();
        assert_eq!(ids, vec!["parent-1", "worker-1"]);
        assert_eq!(agents.visible[1].depth, 1);
        let text = lines(&render(&mut agents, 120, 36)).join("\n");
        assert!(text.contains("Ship export"), "{text}");
        assert!(text.contains("Check fixtures"), "{text}");
        let parent_pos = agents
            .visible
            .iter()
            .position(|row| row.index == 0)
            .unwrap();
        let worker_pos = agents
            .visible
            .iter()
            .position(|row| row.index == 1)
            .unwrap();
        agents.selection.select(Some(worker_pos));
        let text = lines(&render(&mut agents, 120, 36)).join("\n");
        let selected_line = text.lines().find(|line| line.contains("›")).unwrap();
        assert!(
            selected_line.contains("Check fixtures"),
            "{selected_line:?}"
        );
        assert_eq!(agents.current().unwrap().session_id, "worker-1");
        agents.selection.select(Some(parent_pos));
        assert_eq!(agents.current().unwrap().session_id, "parent-1");
    }

    #[test]
    fn selection_identity_survives_refresh_and_new_failures_resurface() {
        let mut agents = agents(fixture());
        let completed_pos = agents
            .visible
            .iter()
            .position(|item| {
                agents.catalog.as_ref().unwrap().sessions[item.index].session_id == "completed-1"
            })
            .unwrap();
        agents.selection.select(Some(completed_pos));
        assert_eq!(agents.current().unwrap().session_id, "completed-1");
        let mut updated = fixture();
        updated.reverse();
        updated
            .iter_mut()
            .find(|row| row.session_id == "completed-1")
            .unwrap()
            .task_title = Some("Export report v2".into());
        assert!(!agents.update(catalog(updated)));
        assert_eq!(agents.current().unwrap().session_id, "completed-1");
        assert_eq!(
            agents.current().unwrap().task_title.as_deref(),
            Some("Export report v2")
        );

        let mut fresh = session("fresh-failure", "New failing check", "failed");
        fresh.updated_at_unix_ns = 999;
        let mut next = fixture();
        next.iter_mut()
            .find(|row| row.session_id == "completed-1")
            .unwrap()
            .task_title = Some("Export report v2".into());
        next.push(fresh);
        agents.update(catalog(next));
        let text = lines(&render(&mut agents, 120, 36)).join("\n");
        let needs = text.find("NEEDS ATTENTION").unwrap();
        let fresh_pos = text.find("New failing check").unwrap();
        let completed_pos = text.find("Export report v2").unwrap();
        assert!(needs < fresh_pos && fresh_pos < completed_pos, "{text}");
        assert_eq!(agents.current().unwrap().session_id, "completed-1");
    }

    #[test]
    fn keyboard_navigation_keeps_order_frozen_and_filters_cycle_four_states() {
        let mut agents = agents(fixture());
        let order: Vec<_> = agents.visible.iter().map(|row| row.index).collect();
        agents.move_selection(true);
        let first = agents.current().unwrap().session_id.clone();
        agents.move_selection(true);
        assert_ne!(agents.current().unwrap().session_id, first);
        let after: Vec<_> = agents.visible.iter().map(|row| row.index).collect();
        assert_eq!(order, after);
        assert_eq!(Filter::All.next(), Filter::Attention);
        assert_eq!(Filter::Attention.next(), Filter::Active);
        assert_eq!(Filter::Active.next(), Filter::Finished);
        assert_eq!(Filter::Finished.next(), Filter::All);
    }

    #[test]
    fn responsive_layouts_clip_without_horizontal_overflow() {
        let mut long = session(
            "long-1",
            "TASK-RESIZE 修复重试 👩‍💻 很长很长的任务标题以及更多内容",
            "failed",
        );
        long.native_context = Some(Box::new(NativeSessionContext {
            last_activity: Some(
                "Editing storage queries 修复 with a very long trailing activity description that must clip"
                    .into(),
            ),
            ..NativeSessionContext::default()
        }));
        let mut long_completed = session(
            "long-2",
            "TASK-READY 发布验证以及很长的任务标题",
            "completed",
        );
        long_completed.home_evidence.observed = Some(Box::new(outcome::ObservedOutcome {
            changes: vec!["14 files changed in storage and query layers".into()],
            checks: vec!["128 tests passed across the workspace".into()],
            ..Default::default()
        }));
        let mut agents = agents(vec![long, long_completed]);
        for (width, height) in [(160, 45), (120, 36), (80, 24), (60, 18)] {
            let buffer = render(&mut agents, width, height);
            let rows = lines(&buffer);
            for row in &rows {
                assert!(
                    usize::from(row.cell_width()) <= usize::from(width),
                    "{width}x{height}: overflow {row:?}"
                );
            }
            let text = rows.join("\n");
            assert!(text.contains("AGENTURM"), "{width}x{height}: {text}");
            assert!(text.contains("NEEDS ATTENTION"), "{width}x{height}: {text}");
            assert!(text.contains("COMPLETED"), "{width}x{height}: {text}");
            assert!(text.contains("All"), "{width}x{height}: {text}");
            assert!(text.contains("Needs attention"), "{width}x{height}: {text}");
            assert!(text.contains("Working"), "{width}x{height}: {text}");
            assert!(text.contains("Completed"), "{width}x{height}: {text}");
            assert!(text.contains("/ Search"), "{width}x{height}: {text}");
            assert_eq!(
                text.contains('│'),
                width >= 120,
                "{width}x{height}: split layout mismatch:\n{text}"
            );
            if width < 120 {
                assert!(
                    text.contains('…'),
                    "{width}x{height}: clipped text should carry an ellipsis:\n{text}"
                );
            }
        }
    }

    #[test]
    fn real_workspace_draw_path_uses_outcome_screen_and_search_isolates_typing() {
        let mut workspace = Workspace::new();
        workspace.agents.update(catalog(fixture()));
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        terminal
            .draw(|frame| super::super::draw_workspace(frame, &mut workspace))
            .unwrap();
        let text = lines(terminal.backend().buffer()).join("\n");
        assert!(text.contains("AGENTURM"), "{text}");
        assert!(text.contains("NEEDS ATTENTION"), "{text}");
        assert!(text.contains("COMPLETED"), "{text}");
        let (sender, _requests) = mpsc::channel();
        let key = |code| event::KeyEvent::new(code, event::KeyModifiers::NONE);
        workspace.key(&sender, key(KeyCode::Down));
        let after_down = workspace.agents.current().unwrap().session_id.clone();
        assert_ne!(after_down, "failed-1");
        workspace.key(&sender, key(KeyCode::Char('/')));
        workspace.key(&sender, key(KeyCode::Char('q')));
        assert!(
            workspace.agents.editing,
            "typing q while searching must not quit"
        );
        assert_eq!(workspace.agents.search, "q");
        assert_eq!(workspace.agents.visible.len(), 1);
    }

    #[test]
    fn search_typing_stays_isolated_and_filter_click_surface_renders() {
        let mut agents = agents(fixture());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut pointer = navigation::Pointer::default();
        agents.editing = true;
        agents.search = "refund".into();
        agents.apply_filters(None);
        terminal
            .draw(|frame| draw(frame, &mut agents, false, None, &mut pointer))
            .unwrap();
        let text = lines(terminal.backend().buffer()).join("\n");
        assert!(
            text.contains("Search agents") || text.contains("refund"),
            "{text}"
        );
        assert!(text.contains("Refund retry"), "{text}");
        assert!(!text.contains("Storage queries"), "{text}");
        assert!(text.contains("1 shown"), "{text}");
        assert!(
            pointer.has_target(Target::Filter(Filter::Finished)),
            "filter click targets are registered"
        );
    }
}
