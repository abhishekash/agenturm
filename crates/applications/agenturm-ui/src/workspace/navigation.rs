//! Cockpit navigation targets use the same cell bounds as the rendered controls.
use super::*;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::io::Write;
use std::panic::PanicHookInfo;

/// Secondary destinations live behind the primary Inspect control. Their
/// numeric keys remain independent mappings owned by keymap::NAVIGATION.
pub(super) const INSPECT_DESTINATIONS: [Destination; 7] = [
    Destination::Mcp,
    Destination::Traces,
    Destination::Host,
    Destination::Metrics,
    Destination::Findings,
    Destination::Operations,
    Destination::Usage,
];

const INSPECT_DETAILS: [(&str, &str); 7] = [
    ("MCP", "MCP calls across authorized sources"),
    ("Traces", "Recorded execution traces"),
    ("Host", "Current or recorded host evidence"),
    ("Metrics", "Retained metric instruments"),
    ("Findings", "Recorded findings across authorized sources"),
    ("Operations", "Retained operation evidence · key 9"),
    ("Usage", "Combined retained usage · key U"),
];

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum PickerControl {
    #[default]
    Search,
    Destination(Destination),
    Session(SessionView),
    Back,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PickerItem {
    Destination(Destination),
    Session(SessionView),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PickerOutcome {
    None,
    Close,
    Open(Destination),
    OpenSession(SessionView),
    Help,
}

const SESSION_INSPECT: [(SessionView, &str, &str); 8] = [
    (
        SessionView::Details,
        "Details",
        "Environment and context for this run",
    ),
    (SessionView::Mcp, "MCP", "MCP calls for this run"),
    (
        SessionView::Tools,
        "Operations",
        "Recorded tool operations for this run",
    ),
    (
        SessionView::Permissions,
        "Permissions",
        "Permission timeline for this run",
    ),
    (SessionView::Review, "Review", "Review this run"),
    (SessionView::Usage, "Usage", "Retained usage for this run"),
    (
        SessionView::Metrics,
        "Metrics",
        "Metric instruments for this run",
    ),
    (SessionView::Traces, "Traces", "Traces linked to this run"),
];

fn session_inspect_copy(view: SessionView) -> (&'static str, &'static str) {
    SESSION_INSPECT
        .iter()
        .find(|(candidate, _, _)| *candidate == view)
        .map(|(_, label, detail)| (*label, *detail))
        .unwrap_or(("", ""))
}

#[derive(Debug, Default)]
pub(super) struct InspectPicker {
    open: bool,
    query: String,
    focus: PickerControl,
    selected: usize,
    session_entries: Vec<SessionView>,
}

impl InspectPicker {
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn open_for(&mut self, in_session: bool) {
        self.open = true;
        self.query.clear();
        self.focus = PickerControl::Search;
        self.selected = 0;
        self.session_entries = if in_session {
            SESSION_INSPECT.iter().map(|(view, _, _)| *view).collect()
        } else {
            Vec::new()
        };
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.focus = PickerControl::Search;
        self.selected = 0;
        self.session_entries.clear();
    }

    fn visible(&self) -> Vec<PickerItem> {
        let query = self.query.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let matches = |label: &str, detail: &str| {
            let haystack = format!("{label} {detail}").to_lowercase();
            words.iter().all(|word| {
                haystack
                    .split_whitespace()
                    .any(|candidate| fuzzy_subsequence(word, candidate))
            })
        };
        let destinations = INSPECT_DESTINATIONS
            .iter()
            .copied()
            .filter(|destination| {
                let (label, detail) = inspect_destination_copy(*destination);
                matches(label, detail)
            })
            .map(PickerItem::Destination);
        let sessions = self.session_entries.iter().copied().filter(|view| {
            let (label, detail) = session_inspect_copy(*view);
            matches(label, detail)
        });
        sessions
            .map(PickerItem::Session)
            .chain(destinations)
            .collect()
    }

    fn controls(&self) -> Vec<PickerControl> {
        let mut controls = vec![PickerControl::Search];
        controls.extend(self.visible().into_iter().map(|item| match item {
            PickerItem::Destination(destination) => PickerControl::Destination(destination),
            PickerItem::Session(view) => PickerControl::Session(view),
        }));
        controls.push(PickerControl::Back);
        controls
    }

    fn refresh(&mut self) {
        let visible = self.visible();
        self.selected = self.selected.min(visible.len().saturating_sub(1));
        let present = |item: &PickerItem| visible.contains(item);
        match self.focus {
            PickerControl::Destination(destination)
                if !present(&PickerItem::Destination(destination)) =>
            {
                self.focus = PickerControl::Search;
            }
            PickerControl::Session(view) if !present(&PickerItem::Session(view)) => {
                self.focus = PickerControl::Search;
            }
            _ => {}
        }
        if self.focus == PickerControl::Search {
            // Search has no highlighted destination row, so Enter always
            // activates the first visible match rather than a remembered row.
            self.selected = 0;
        }
    }

    fn control_for(item: PickerItem) -> PickerControl {
        match item {
            PickerItem::Destination(destination) => PickerControl::Destination(destination),
            PickerItem::Session(view) => PickerControl::Session(view),
        }
    }

    fn item_for(control: PickerControl) -> Option<PickerItem> {
        match control {
            PickerControl::Destination(destination) => Some(PickerItem::Destination(destination)),
            PickerControl::Session(view) => Some(PickerItem::Session(view)),
            PickerControl::Search | PickerControl::Back => None,
        }
    }

    fn cycle_focus(&mut self, forward: bool) {
        let controls = self.controls();
        if controls.is_empty() {
            self.focus = PickerControl::Search;
            self.selected = 0;
            return;
        }
        let current = controls
            .iter()
            .position(|control| *control == self.focus)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % controls.len()
        } else {
            (current + controls.len() - 1) % controls.len()
        };
        self.focus = controls[next];
        if let Some(item) = Self::item_for(self.focus)
            && let Some(position) = self
                .visible()
                .iter()
                .position(|candidate| *candidate == item)
        {
            self.selected = position;
        } else if self.focus == PickerControl::Search {
            self.selected = 0;
        }
    }

    fn move_focus(&mut self, down: bool) {
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let current = Self::item_for(self.focus)
            .and_then(|item| visible.iter().position(|candidate| *candidate == item));
        let next = match (current, down) {
            (Some(index), true) => (index + 1) % visible.len(),
            (Some(index), false) => (index + visible.len() - 1) % visible.len(),
            (None, true) => 0,
            (None, false) => visible.len() - 1,
        };
        self.selected = next;
        self.focus = Self::control_for(visible[next]);
    }

    fn activate(&mut self) -> PickerOutcome {
        let item = match self.focus {
            PickerControl::Back => {
                self.close();
                return PickerOutcome::Close;
            }
            PickerControl::Destination(destination) => Some(PickerItem::Destination(destination)),
            PickerControl::Session(view) => Some(PickerItem::Session(view)),
            PickerControl::Search => {
                let visible = self.visible();
                visible
                    .get(self.selected.min(visible.len().saturating_sub(1)))
                    .copied()
            }
        };
        match item {
            Some(PickerItem::Destination(destination)) => {
                self.close();
                PickerOutcome::Open(destination)
            }
            Some(PickerItem::Session(view)) => {
                self.close();
                PickerOutcome::OpenSession(view)
            }
            None => PickerOutcome::None,
        }
    }

    fn push_text(&mut self, ch: char) {
        if self.query.len() + ch.len_utf8() > 128 {
            return;
        }
        self.query.push(ch);
        self.focus = PickerControl::Search;
        self.selected = 0;
        self.refresh();
    }

    fn backspace(&mut self) {
        if self.query.pop().is_some() {
            self.focus = PickerControl::Search;
            self.selected = 0;
            self.refresh();
        }
    }

    /// Consumes every key while open. Typing is always search text, including
    /// digits, `q`, `?`, `:`, and action letters.
    pub(super) fn key(&mut self, key: KeyEvent) -> PickerOutcome {
        if !self.open {
            return PickerOutcome::None;
        }
        if key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
        {
            self.cycle_focus(false);
            return PickerOutcome::None;
        }
        let code = keymap::plain(key).unwrap_or(KeyCode::Null);
        match code {
            KeyCode::Esc => {
                self.close();
                PickerOutcome::Close
            }
            KeyCode::F(1) => PickerOutcome::Help,
            KeyCode::Tab => {
                self.cycle_focus(true);
                PickerOutcome::None
            }
            KeyCode::BackTab => {
                self.cycle_focus(false);
                PickerOutcome::None
            }
            KeyCode::Down => {
                self.move_focus(true);
                PickerOutcome::None
            }
            KeyCode::Up => {
                self.move_focus(false);
                PickerOutcome::None
            }
            KeyCode::Enter => self.activate(),
            KeyCode::Backspace => {
                self.backspace();
                PickerOutcome::None
            }
            _ => {
                if let Some(ch) = keymap::text_key(key) {
                    self.push_text(ch);
                }
                PickerOutcome::None
            }
        }
    }

    pub(super) fn click(&mut self, control: PickerControl) -> PickerOutcome {
        if !self.open {
            return PickerOutcome::None;
        }
        match control {
            PickerControl::Search => {
                self.focus = PickerControl::Search;
                self.selected = 0;
                PickerOutcome::None
            }
            PickerControl::Back => {
                self.close();
                PickerOutcome::Close
            }
            PickerControl::Destination(destination) => {
                let item = PickerItem::Destination(destination);
                let visible = self.visible();
                if let Some(position) = visible.iter().position(|candidate| *candidate == item) {
                    self.focus = PickerControl::Destination(destination);
                    self.selected = position;
                    self.close();
                    PickerOutcome::Open(destination)
                } else {
                    PickerOutcome::None
                }
            }
            PickerControl::Session(view) => {
                let item = PickerItem::Session(view);
                let visible = self.visible();
                if let Some(position) = visible.iter().position(|candidate| *candidate == item) {
                    self.focus = PickerControl::Session(view);
                    self.selected = position;
                    self.close();
                    PickerOutcome::OpenSession(view)
                } else {
                    PickerOutcome::None
                }
            }
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, pointer: &mut Pointer) {
        if !self.open {
            return;
        }
        let area = frame.area();
        let width = area.width.saturating_sub(2).min(76);
        let height = area.height.saturating_sub(2).min(14);
        if width < 24 || height < 8 {
            theme::resize_notice(frame, "26×10 for inspect");
            return;
        }
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        crate::components::open_overlay(frame, area, popup);
        let block = crate::components::dialog(" Inspect ", popup.width);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let [search, count, list, back, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        let search_focused = self.focus == PickerControl::Search;
        let search_label = if search_focused {
            "› Search"
        } else {
            "  Search"
        };
        crate::components::draw_field(
            frame,
            search,
            search_label,
            &self.query,
            "type to filter destinations…",
            search_focused,
        );
        pointer.add(search, Target::InspectPicker(PickerControl::Search));

        let visible = self.visible();
        let count_text = if self.query.trim().is_empty() {
            String::new()
        } else {
            format!(
                " {} match{}",
                visible.len(),
                if visible.len() == 1 { "" } else { "es" }
            )
        };
        frame.render_widget(Paragraph::new(count_text).style(theme::muted()), count);

        if visible.is_empty() {
            frame.render_widget(
                Paragraph::new("  No matching destination · Backspace or Esc")
                    .style(theme::muted()),
                Rect::new(list.x, list.y, list.width, 1),
            );
        } else {
            let rows = usize::from(list.height).max(1);
            let selected_index = Self::item_for(self.focus)
                .and_then(|item| visible.iter().position(|candidate| *candidate == item))
                .unwrap_or(0);
            let offset = selected_index.saturating_sub(rows.saturating_sub(1));
            let starting_y = list
                .y
                .saturating_sub(u16::try_from(offset).unwrap_or(u16::MAX));
            let _ = starting_y;
            for (slot, item) in visible.iter().skip(offset).enumerate() {
                let y = list.y + u16::try_from(slot).unwrap_or(0);
                if y >= list.bottom() {
                    break;
                }
                let focused = Self::item_for(self.focus) == Some(*item);
                let (label, detail) = match item {
                    PickerItem::Destination(destination) => inspect_destination_copy(*destination),
                    PickerItem::Session(view) => session_inspect_copy(*view),
                };
                let marker = if focused { "› " } else { "  " };
                let row_style = if focused {
                    selection_style()
                } else {
                    surface(theme::palette().surface)
                };
                let marker_style = if focused {
                    selection_style()
                } else {
                    theme::muted()
                };
                let label_style = if focused {
                    selection_style()
                } else {
                    theme::foreground(theme::palette().text)
                };
                let detail_style = if focused {
                    selection_style()
                } else {
                    theme::muted()
                };
                let line = Line::from(vec![
                    Span::styled(marker, marker_style),
                    Span::styled(label, label_style),
                    Span::styled(format!("  {detail}"), detail_style),
                ]);
                let row = Rect::new(list.x, y, list.width, 1);
                frame.render_widget(Paragraph::new(line).style(row_style), row);
                pointer.add(row, Target::InspectPicker(Self::control_for(*item)));
            }
        }

        let back_focused = self.focus == PickerControl::Back;
        let back_style = if back_focused {
            selection_style()
        } else {
            theme::foreground(theme::palette().text)
        };
        let back_line = Line::from(vec![
            Span::styled(
                if back_focused { "› " } else { "  " },
                if back_focused {
                    selection_style()
                } else {
                    theme::muted()
                },
            ),
            Span::styled("Back", back_style),
            Span::styled(
                "  Esc returns to the exact origin",
                if back_focused {
                    selection_style()
                } else {
                    theme::muted()
                },
            ),
        ]);
        frame.render_widget(
            Paragraph::new(back_line).style(if back_focused {
                selection_style()
            } else {
                surface(theme::palette().surface)
            }),
            back,
        );
        pointer.add(back, Target::InspectPicker(PickerControl::Back));

        let hints = if hint.width >= 66 {
            "type to filter · Tab/Shift+Tab focus · ↑↓ move · Enter open · Esc back"
        } else {
            "Tab focus · Enter open · Esc back"
        };
        frame.render_widget(Paragraph::new(hints).centered().style(theme::muted()), hint);
    }
}

fn inspect_destination_copy(destination: Destination) -> (&'static str, &'static str) {
    match INSPECT_DESTINATIONS
        .iter()
        .position(|candidate| *candidate == destination)
    {
        Some(index) => INSPECT_DETAILS[index],
        None => ("", ""),
    }
}

fn fuzzy_subsequence(query: &str, candidate: &str) -> bool {
    let mut chars = candidate.chars();
    query
        .chars()
        .all(|wanted| chars.any(|actual| actual == wanted))
}

fn inspect_destination(destination: Destination) -> bool {
    INSPECT_DESTINATIONS.contains(&destination)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Target {
    View(Destination),
    Inspect,
    InspectPicker(PickerControl),
    Section(inspector::Tab),
    Pane(usize),
    Filter(Filter),
    Task(usize),
    HomeRequest(usize),
    HomeTask(usize),
    HomeMore(usize),
    ToggleChildren(usize),
    Key(KeyCode),
}

#[derive(Default)]
pub(crate) struct Pointer {
    hits: Vec<(Rect, Target)>,
    roster: Rect,
    pub(super) backfilling: bool,
    task_click: Option<((String, String), Instant)>,
}

impl Pointer {
    pub(super) fn reset_click(&mut self) {
        self.task_click = None;
    }

    pub(super) fn clear_frame(&mut self) {
        self.hits.clear();
        self.roster = Rect::ZERO;
    }

    pub(super) fn add(&mut self, area: Rect, target: Target) {
        if !area.is_empty() {
            self.hits.push((area, target));
        }
    }

    pub(super) fn span(&mut self, row: Rect, x: u16, span: &Span<'_>, target: Target) {
        let width = (span.width() as u16).min(row.right().saturating_sub(x));
        self.add(Rect::new(x, row.y, width, 1), target);
    }

    pub(crate) fn pane(&mut self, row: Rect, x: u16, span: &Span<'_>, index: usize) {
        self.span(row, x, span, Target::Pane(index));
    }

    pub(super) fn set_roster(&mut self, area: Rect) {
        self.roster = area;
    }

    #[cfg(test)]
    pub(super) fn has_target(&self, target: Target) -> bool {
        self.hits.iter().any(|(_, candidate)| *candidate == target)
    }
}

pub(super) fn view_bar(
    frame: &mut Frame,
    area: Rect,
    selected: Destination,
    pointer: &mut Pointer,
) {
    let full = area.width >= 78;
    let prefix = " ";
    let mut x = area.x + prefix.len() as u16;
    let mut spans = vec![Span::styled(prefix, theme::muted())];
    let primary = [
        (
            keymap::NAVIGATION[0].0,
            crate::decision_commands::destination_label(Destination::Agents),
            Some(Destination::Agents),
        ),
        (
            keymap::NAVIGATION[1].0,
            crate::decision_commands::destination_label(Destination::Activity),
            Some(Destination::Activity),
        ),
        (keymap::INSPECT_PICKER_KEY, "Inspect", None),
    ];
    for (key, label, destination) in primary {
        let text = if destination == Some(Destination::Activity) && pointer.backfilling {
            if full {
                "2 Activity · Backfilling".to_owned()
            } else {
                "2 Backfilling".to_owned()
            }
        } else {
            format!("{key} {label}")
        };
        let active = match destination {
            Some(destination) => destination == selected,
            None => inspect_destination(selected),
        };
        let span = crate::components::tab(text, active);
        match destination {
            Some(destination) => pointer.span(area, x, &span, Target::View(destination)),
            None => pointer.span(area, x, &span, Target::Inspect),
        }
        x += span.width() as u16 + if full { 2 } else { 1 };
        spans.push(span);
        spans.push(Span::raw(if full { "  " } else { " " }));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(surface(theme::palette().surface)),
        area,
    );
}

pub(super) fn destination(selection: &HistorySelection) -> Destination {
    match selection {
        HistorySelection::All(WorkspaceView::Activity) => Destination::Activity,
        HistorySelection::All(WorkspaceView::Mcp)
        | HistorySelection::McpSearch {
            scope: McpSearchScope::All,
            ..
        } => Destination::Mcp,
        HistorySelection::All(WorkspaceView::Traces) => Destination::Traces,
        HistorySelection::All(WorkspaceView::Host) => Destination::Host,
        HistorySelection::All(WorkspaceView::Metrics) => Destination::Metrics,
        HistorySelection::All(WorkspaceView::Findings) => Destination::Findings,
        HistorySelection::All(WorkspaceView::Operations) => Destination::Operations,
        HistorySelection::All(WorkspaceView::Usage) => Destination::Usage,
        _ => Destination::Agents,
    }
}

pub(super) fn history_bar(
    frame: &mut Frame,
    area: Rect,
    selected: Destination,
    pointer: &mut Pointer,
) -> Rect {
    if area.width < MIN_WIDTH || area.height <= MIN_HEIGHT {
        return area;
    }
    let [bar, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    view_bar(frame, bar, selected, pointer);
    body
}

impl Workspace {
    pub(super) fn mouse(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        event: MouseEvent,
    ) -> bool {
        if !event.modifiers.is_empty() || matches!(self.pending, Some(Change::FindingSource { .. }))
        {
            return false;
        }
        let position = ratatui::layout::Position::new(event.column, event.row);
        // Prompt content has its own rendered row/reader bounds. Modal help,
        // palettes and the Inspect picker must not click through.
        if self.prompt.is_none()
            && !self.help.is_open()
            && !self.palette.is_open()
            && !self.inspect_picker.is_open()
            && let Some(nav) = &mut self.prompt_nav
            && let Some(code) = nav.mouse(event)
        {
            self.prompt_nav_key(sender, plain_code(code));
            self.reconcile_reads();
            return true;
        }
        match event.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if self.pointer.roster.contains(position) =>
            {
                self.pointer.task_click = None;
                self.agents.scroll_roster(
                    event.kind == MouseEventKind::ScrollDown,
                    self.pointer.roster.height.saturating_sub(1),
                )
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let target = self
                    .pointer
                    .hits
                    .iter()
                    .rev()
                    .find_map(|(area, target)| area.contains(position).then_some(*target));
                let last_click = self.pointer.task_click.take();
                let Some(target) = target else { return false };
                // Buttons on the roster finish any inline search, just as Enter does.
                if self.agents.editing && self.history.is_empty() {
                    self.agents.editing = false;
                }
                match target {
                    Target::View(destination) => self.switch_view(sender, destination),
                    Target::Inspect => self.open_inspect_picker(),
                    Target::InspectPicker(control) => match self.inspect_picker.click(control) {
                        PickerOutcome::None | PickerOutcome::Close => {}
                        PickerOutcome::Open(destination) => {
                            self.switch_view(sender, destination);
                        }
                        PickerOutcome::OpenSession(view) => {
                            if let Some(session) = self.selected_session().cloned() {
                                self.select_session_mode(sender, session, view);
                            }
                        }
                        PickerOutcome::Help => self.open_help(),
                    },
                    Target::Section(tab) => self.select_inspector_tab(sender, tab),
                    Target::Pane(index) => {
                        if let Some(view) = self.history.last_mut()
                            && index != view.page.ui.selected
                        {
                            view.page.ui.select_pane(index);
                        }
                    }
                    Target::Filter(filter) => self.set_filter(filter),
                    Target::Key(code) => {
                        if code == KeyCode::F(2) {
                            self.theme_request = true;
                        } else {
                            self.dispatch_key(sender, plain_code(code));
                        }
                    }
                    Target::ToggleChildren(position) => {
                        let before = self.agents.current().map(session_key);
                        self.agents.selection.select(Some(position));
                        self.agents.show_more_selected = false;
                        let expand = self
                            .agents
                            .current()
                            .is_some_and(|row| self.agents.collapsed.contains(&session_key(row)));
                        self.agents.expand(expand);
                        self.roster_selection_changed(
                            before,
                            self.agents.current().map(session_key),
                        );
                    }
                    Target::HomeRequest(index)
                    | Target::HomeTask(index)
                    | Target::HomeMore(index) => {
                        if self.home.active
                            && self.history.is_empty()
                            && self.request_detail.is_none()
                            && self.home.frame_revision == Some(self.agents.home_revision)
                        {
                            self.home_open(sender, index);
                        }
                    }
                    Target::Task(position) => {
                        let before = self.agents.current().map(session_key);
                        self.agents.wheel_scrolling = false;
                        self.agents.selection.select(Some(position));
                        self.agents.show_more_selected = false;
                        self.roster_selection_changed(
                            before,
                            self.agents.current().map(session_key),
                        );
                        if let Some(identity) = self.agents.current().map(session_key) {
                            if last_click.is_some_and(|(last, at)| {
                                last == identity && at.elapsed() <= Duration::from_millis(400)
                            }) {
                                self.agent_key(sender, plain_code(KeyCode::Enter));
                            } else {
                                self.pointer.task_click = Some((identity, Instant::now()));
                            }
                        }
                    }
                }
                self.reconcile_reads();
                true
            }
            _ => false,
        }
    }
}

// Only click and wheel reports on VT terminals. Hover and drag would wake the
// foreground loop for every pointer movement, even when the frame is unchanged.
fn set_mouse(enabled: bool) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        let mut output = io::stdout().lock();
        output.write_all(if enabled {
            b"\x1b[?1000h\x1b[?1006h"
        } else {
            b"\x1b[?1006l\x1b[?1000l"
        })?;
        output.flush()
    }
    #[cfg(windows)]
    {
        if enabled {
            crossterm::execute!(io::stdout(), event::EnableMouseCapture)
        } else {
            crossterm::execute!(io::stdout(), event::DisableMouseCapture)
        }
    }
}

type PanicHook = dyn Fn(&PanicHookInfo<'_>) + Send + Sync;

pub(super) struct MouseCapture(Option<Arc<PanicHook>>);

impl MouseCapture {
    pub(super) fn start() -> io::Result<Self> {
        if std::env::var_os("AGENTURM_NO_MOUSE").is_some_and(|value| value == "1") {
            return Ok(Self(None));
        }
        let previous: Arc<PanicHook> = std::panic::take_hook().into();
        let fallback = Arc::clone(&previous);
        std::panic::set_hook(Box::new(move |info| {
            let _ = set_mouse(false);
            fallback(info);
        }));
        let capture = Self(Some(previous));
        set_mouse(true)?;
        Ok(capture)
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take()
            && !std::thread::panicking()
        {
            let _ = set_mouse(false);
            std::panic::set_hook(Box::new(move |info| previous(info)));
        }
    }
}
