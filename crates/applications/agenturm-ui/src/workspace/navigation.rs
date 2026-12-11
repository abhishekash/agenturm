//! Cockpit navigation targets use the same cell bounds as the rendered controls.
use super::*;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::io::Write;
use std::panic::PanicHookInfo;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Target {
    View(Destination),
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
}

pub(super) fn view_bar(
    frame: &mut Frame,
    area: Rect,
    selected: Destination,
    pointer: &mut Pointer,
) {
    let full = area.width >= 78;
    let compact = area.width >= 60;
    let prefix = " ";
    let mut x = area.x + prefix.len() as u16;
    let mut spans = vec![Span::styled(prefix, theme::muted())];
    for ((key, destination, label), (short, tiny)) in keymap::NAVIGATION.iter().zip([
        ("Agents", "Agts"),
        ("Work log", "Log"),
        ("MCP", "MCP"),
        ("Traces", "Tr"),
        ("Host", "H"),
        ("Metrics", "M"),
        ("Find", "F"),
    ]) {
        let label = if full {
            label
        } else if compact {
            short
        } else {
            tiny
        };
        let text = if *destination == Destination::Activity && pointer.backfilling {
            if full {
                "2 Work log · Backfilling".to_owned()
            } else {
                "2 Backfilling".to_owned()
            }
        } else {
            format!("{key} {label}")
        };
        let span = crate::components::tab(text, *destination == selected);
        pointer.span(area, x, &span, Target::View(*destination));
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
        // Prompt content has its own rendered row/reader bounds. Modal help
        // and palettes must not click through to those underlying regions.
        if self.prompt.is_none()
            && !self.help.is_open()
            && !self.palette.is_open()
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
                        self.agents.selection.select(Some(position));
                        self.agents.show_more_selected = false;
                        let expand = self
                            .agents
                            .current()
                            .is_some_and(|row| self.agents.collapsed.contains(&session_key(row)));
                        self.agents.expand(expand);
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
                        self.agents.wheel_scrolling = false;
                        self.agents.selection.select(Some(position));
                        self.agents.show_more_selected = false;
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
