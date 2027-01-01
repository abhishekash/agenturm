//! Keyboard editor and bounded evidence results for the investigation overlay.

use super::{WorkAnchor, WorkCommand};
use crate::theme;
use crate::time_format;
use crate::workspace::command_center::CatalogLabels;
use crate::{RecordedTurn, heading_style, label_style, panel, surface, visible_text};
use agenturm_kernel::retained_history::RetainedFindingMode;
use agenturm_kernel::{ObservationPosition, ReadSnapshot};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};
use std::collections::BTreeSet;

pub const MAX_INVESTIGATION_QUERY_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvestigationKind {
    Failures,
    Instruction,
    Path,
    Command,
    FailedCommand,
}

impl InvestigationKind {
    const ALL: [Self; 5] = [
        Self::Failures,
        Self::Instruction,
        Self::Path,
        Self::Command,
        Self::FailedCommand,
    ];

    pub fn is_private(self) -> bool {
        self != Self::Failures
    }

    fn label(self) -> &'static str {
        match self {
            Self::Failures => "Failures",
            Self::Instruction => "Instruction",
            Self::Path => "Path",
            Self::Command => "Command",
            Self::FailedCommand => "Failed command",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Failures => "Reported lifecycle, tool, MCP, check, trace and log failures",
            Self::Instruction => "Literal instruction phrase",
            Self::Path => "Exact recorded path",
            Self::Command => "Literal command phrase",
            Self::FailedCommand => "Literal source-confirmed failed command phrase",
        }
    }
}

pub struct InvestigationRead {
    pub kind: InvestigationKind,
    pub query: String,
    pub owner: Option<WorkAnchor>,
    pub history_identity: Option<String>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub cursor: Option<String>,
    pub selected_history: Option<SelectedHistory>,
}

/// A shortcut must prove its selected history even when an older archive has
/// no persisted history identity.
pub struct SelectedHistory {
    pub local_file: Option<LocalHistoryFile>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalHistoryFile {
    pub identity: [u8; 32],
    pub version: [u8; 32],
}

#[derive(Clone)]
pub struct InvestigationMatch {
    pub position: ObservationPosition,
    pub session: Option<String>,
    pub turn: Option<String>,
    pub worker: Option<String>,
    pub operation: Option<String>,
    pub label: &'static str,
    /// Recorded category or named tool, without captured arguments or output.
    pub action: Option<String>,
    pub source_reference: Option<String>,
}

/// Recovery state attached to one recorded failure occurrence from exact
/// incident grouping. Missing incident metadata stays `NotTracked`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)] // NotTracked is the honest fallback when O wiring has no incident row.
pub enum FailureRecoveryState {
    Unresolved,
    Recovered,
    NotTracked,
}

/// Exact incident presentation bound to a failure row position. The UI only
/// displays causes supplied by the incident projection; a missing cause stays
/// absent instead of being inferred.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailureIncidentView {
    /// Opaque grouping key used only to avoid repeating one incident's cause
    /// across linked signal rows; never rendered.
    pub incident_id: String,
    pub position: ObservationPosition,
    pub state: FailureRecoveryState,
    pub operation: String,
    pub causes: Vec<String>,
    pub recovered_at_unix_ns: Option<u64>,
}

pub struct InvestigationPage {
    pub rows: Vec<InvestigationMatch>,
    pub history_identity: Option<String>,
    pub snapshot_id: ReadSnapshot,
    pub inspected: usize,
    pub verified: Option<usize>,
    pub unavailable: usize,
    pub next_cursor: Option<String>,
    pub failure_mode: Option<RetainedFindingMode>,
    /// Incident recovery/cause rows aligned by exact failure position.
    pub failure_incidents: Vec<FailureIncidentView>,
}

pub(crate) enum InvestigationInput {
    Close,
    Read(Box<InvestigationRead>),
    Turns(Box<WorkCommand>),
    Reveal {
        reference: String,
        history_identity: Option<String>,
    },
    Edited,
    Handled,
}

struct WorkerTurns {
    turns: Vec<RecordedTurn>,
    has_more: bool,
    next_before: Option<ObservationPosition>,
}

pub(crate) struct Investigation {
    owner: Option<WorkAnchor>,
    history_identity: Option<String>,
    snapshot_id: Option<ReadSnapshot>,
    all_sources: bool,
    recorded_failures: bool,
    local_history_file: Option<LocalHistoryFile>,
    kind: InvestigationKind,
    query: String,
    worker_turns: Option<WorkerTurns>,
    page: Option<InvestigationPage>,
    previous: Vec<InvestigationPage>,
    page_number: usize,
    advancing: bool,
    selection: ListState,
    references: Option<u16>,
    failure_incidents: Vec<FailureIncidentView>,
}

const MAX_PREVIOUS_PAGES: usize = 4;

impl Investigation {
    pub fn new(
        owner: Option<WorkAnchor>,
        history_identity: Option<String>,
        snapshot_id: Option<ReadSnapshot>,
        kind: InvestigationKind,
    ) -> Self {
        Self {
            all_sources: owner.is_none(),
            recorded_failures: false,
            local_history_file: None,
            owner,
            history_identity,
            snapshot_id,
            kind,
            query: String::new(),
            worker_turns: None,
            page: None,
            previous: Vec::new(),
            page_number: 0,
            advancing: false,
            selection: ListState::default(),
            references: None,
            failure_incidents: Vec::new(),
        }
    }

    pub fn recorded_failures(
        owner: WorkAnchor,
        history_identity: Option<String>,
        snapshot_id: ReadSnapshot,
        local_history_file: Option<LocalHistoryFile>,
    ) -> Self {
        let mut investigation = Self::new(
            Some(owner),
            history_identity,
            Some(snapshot_id),
            InvestigationKind::Failures,
        );
        investigation.recorded_failures = true;
        investigation.local_history_file = local_history_file;
        investigation
    }

    fn needs_worker_turn(&self) -> bool {
        self.owner
            .as_ref()
            .is_some_and(|owner| owner.worker.is_some() && owner.turn.is_none())
    }

    fn worker_turns_command(&self, before: Option<ObservationPosition>) -> Option<WorkCommand> {
        self.needs_worker_turn().then_some(())?;
        Some(WorkCommand::InvestigationTurns {
            owner: self.owner.clone()?,
            snapshot_id: self.snapshot_id?,
            history_identity: self.history_identity.clone(),
            selected_history: self.recorded_failures.then_some(SelectedHistory {
                local_file: self.local_history_file,
            }),
            before,
        })
    }

    pub fn worker_turn_request(&self) -> Option<WorkCommand> {
        self.worker_turns_command(None)
    }

    pub fn apply_worker_turns(
        &mut self,
        mut turns: Vec<RecordedTurn>,
        has_more: bool,
        next_before: Option<ObservationPosition>,
    ) {
        let Some(owner) = self.owner.as_ref().filter(|_| self.needs_worker_turn()) else {
            return;
        };
        turns.retain(|turn| {
            Some(turn.snapshot_id) == self.snapshot_id
                && turn.harness_id == owner.source
                && turn.session_id == owner.session
                && turn.worker_id == owner.worker
                && !turn.turn_id.is_empty()
        });
        let next_before = next_before.filter(|before| {
            has_more
                && before.harness_id == owner.source
                && Some(before.snapshot_id) == self.snapshot_id
                && !before.event_id.is_empty()
        });
        if let Some(state) = &mut self.worker_turns {
            for turn in turns {
                if !state
                    .turns
                    .iter()
                    .any(|existing| existing.turn_id == turn.turn_id)
                {
                    state.turns.push(turn);
                }
            }
            state.has_more = has_more;
            state.next_before = next_before;
            if self.selection.selected().is_none() && !state.turns.is_empty() {
                self.selection.select(Some(0));
            }
        } else {
            let nonempty = !turns.is_empty();
            self.selection = ListState::default().with_selected(nonempty.then_some(0));
            self.worker_turns = Some(WorkerTurns {
                turns,
                has_more,
                next_before,
            });
        }
    }

    pub fn initial_failure_read(&self) -> Option<Box<InvestigationRead>> {
        (self.recorded_failures && !self.needs_worker_turn()).then(|| self.request(None))
    }

    /// Bind exact failure incident recovery/cause metadata from the app
    /// projection. Entries only match rows at the exact observation position.
    #[allow(dead_code)] // Wired by the app investigation projection request.
    pub fn apply_failure_incidents(&mut self, incidents: Vec<FailureIncidentView>) {
        self.failure_incidents = incidents;
    }

    fn failure_incident_for_position(
        &self,
        position: &ObservationPosition,
    ) -> Option<&FailureIncidentView> {
        self.failure_incidents
            .iter()
            .find(|incident| &incident.position == position)
    }

    pub fn apply(&mut self, page: InvestigationPage) {
        self.snapshot_id.get_or_insert(page.snapshot_id);
        if self.history_identity.is_none() {
            self.history_identity.clone_from(&page.history_identity);
        }
        if self.advancing {
            if let Some(previous) = self.page.take() {
                if self.previous.len() == MAX_PREVIOUS_PAGES {
                    self.previous.remove(0);
                }
                self.previous.push(previous);
            }
            self.page_number = self.page_number.saturating_add(1).max(1);
        } else if self.page.is_none() {
            self.page_number = 1;
        }
        self.advancing = false;
        self.references = None;
        self.selection = ListState::default().with_selected((!page.rows.is_empty()).then_some(0));
        self.page = Some(page);
    }

    fn reset_pages(&mut self) {
        self.page = None;
        self.previous.clear();
        self.page_number = 0;
        self.advancing = false;
        self.references = None;
    }

    fn selected_row(&self) -> Option<&InvestigationMatch> {
        self.page.as_ref()?.rows.get(self.selection.selected()?)
    }

    fn request(&self, cursor: Option<String>) -> Box<InvestigationRead> {
        let kind = self.kind;
        let all = !kind.is_private() && self.all_sources;
        Box::new(InvestigationRead {
            kind,
            query: if kind.is_private() {
                self.query.clone()
            } else {
                String::new()
            },
            owner: if all { None } else { self.owner.clone() },
            history_identity: self.history_identity.clone(),
            snapshot_id: self.snapshot_id,
            cursor,
            selected_history: self.recorded_failures.then_some(SelectedHistory {
                local_file: self.local_history_file,
            }),
        })
    }

    fn can_toggle_scope(&self) -> bool {
        !self.recorded_failures
            && !self.kind.is_private()
            && self
                .owner
                .as_ref()
                .is_some_and(|owner| owner.worker.is_none())
    }

    fn worker_turn_key(&mut self, key: KeyCode) -> InvestigationInput {
        let Some(state) = &self.worker_turns else {
            return InvestigationInput::Handled;
        };
        match key {
            KeyCode::Up | KeyCode::Down | KeyCode::Char('j' | 'k') => {
                crate::workspace::move_selection(
                    &mut self.selection,
                    state.turns.len(),
                    matches!(key, KeyCode::Down | KeyCode::Char('j')),
                );
            }
            KeyCode::Enter => {
                let selected = self
                    .selection
                    .selected()
                    .and_then(|index| state.turns.get(index).map(|turn| turn.turn_id.clone()));
                if let Some(turn_id) = selected
                    && let Some(owner) = &mut self.owner
                {
                    owner.turn = Some(turn_id);
                    self.selection = ListState::default();
                    return if self.kind.is_private() {
                        InvestigationInput::Edited
                    } else {
                        InvestigationInput::Read(self.request(None))
                    };
                }
            }
            KeyCode::PageDown => {
                if let Some(before) = state.next_before.clone()
                    && let Some(command) = self.worker_turns_command(Some(before))
                {
                    return InvestigationInput::Turns(Box::new(command));
                }
            }
            _ => {}
        }
        InvestigationInput::Handled
    }

    pub fn key(&mut self, event: KeyEvent, loading: bool) -> InvestigationInput {
        let key = crate::keymap::plain(event).unwrap_or(KeyCode::Null);
        if let Some(scroll) = &mut self.references {
            match key {
                KeyCode::Esc | KeyCode::F(3) | KeyCode::Char('#') => self.references = None,
                KeyCode::Up => *scroll = scroll.saturating_sub(1),
                KeyCode::Down => *scroll = scroll.saturating_add(1),
                _ => {}
            }
            return InvestigationInput::Handled;
        }
        if key == KeyCode::Esc {
            return InvestigationInput::Close;
        }
        if loading {
            return InvestigationInput::Handled;
        }
        if self.needs_worker_turn() {
            return self.worker_turn_key(key);
        }
        let kind = self.kind;
        let private = kind.is_private();
        let query_limit = if kind == InvestigationKind::Path {
            512
        } else {
            MAX_INVESTIGATION_QUERY_BYTES
        };
        match key {
            KeyCode::Tab | KeyCode::BackTab if !self.recorded_failures => {
                let modes = InvestigationKind::ALL.len();
                let advance = if key == KeyCode::Tab { 1 } else { modes - 1 };
                self.kind = InvestigationKind::ALL[(self.kind as usize + advance) % modes];
                self.query.clear();
                self.reset_pages();
                return InvestigationInput::Edited;
            }
            KeyCode::Char('s') if self.can_toggle_scope() => {
                self.all_sources = !self.all_sources;
                self.reset_pages();
                return InvestigationInput::Edited;
            }
            KeyCode::Enter => {
                if let Some(reference) = self
                    .page
                    .as_ref()
                    .and_then(|page| page.rows.get(self.selection.selected()?))
                    .and_then(|row| row.source_reference.as_ref())
                {
                    return InvestigationInput::Reveal {
                        reference: reference.clone(),
                        history_identity: self.history_identity.clone(),
                    };
                }
                self.reset_pages();
                return InvestigationInput::Read(self.request(None));
            }
            KeyCode::Char('#') | KeyCode::F(3)
                if (!private || key == KeyCode::F(3)) && self.selected_row().is_some() =>
            {
                self.references = Some(0);
                return InvestigationInput::Handled;
            }
            KeyCode::PageDown
                if let Some(next) =
                    self.page.as_ref().and_then(|page| page.next_cursor.clone()) =>
            {
                self.advancing = true;
                return InvestigationInput::Read(self.request(Some(next)));
            }
            KeyCode::PageUp if !self.previous.is_empty() => {
                if let Some(previous) = self.previous.pop() {
                    self.selection = ListState::default()
                        .with_selected((!previous.rows.is_empty()).then_some(0));
                    self.page_number = self.page_number.saturating_sub(1).max(1);
                    self.page = Some(previous);
                }
                return InvestigationInput::Handled;
            }
            KeyCode::Up | KeyCode::Down if let Some(page) = &self.page => {
                crate::workspace::move_selection(
                    &mut self.selection,
                    page.rows.len(),
                    key == KeyCode::Down,
                );
            }
            KeyCode::Backspace if private => {
                self.query.pop();
                self.reset_pages();
                return InvestigationInput::Edited;
            }
            KeyCode::Char(ch)
                if private
                    && !ch.is_control()
                    && self.query.len() + ch.len_utf8() <= query_limit =>
            {
                self.query.push(ch);
                self.reset_pages();
                return InvestigationInput::Edited;
            }
            _ => {}
        }
        InvestigationInput::Handled
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        loading: bool,
        status: Option<&str>,
        labels: &CatalogLabels,
    ) {
        let area = frame.area();
        if area.width < crate::MIN_WIDTH || area.height < crate::MIN_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small · resize · Esc back"),
                area,
            );
            return;
        }
        if let Some(scroll) = self.references
            && let Some(row) = self.selected_row()
        {
            let incident = self.failure_incident_for_position(&row.position);
            let max_scroll = draw_references(frame, row, incident, labels, scroll);
            self.references = Some(scroll.min(max_scroll));
            return;
        }
        let kind = self.kind;
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(if kind == InvestigationKind::Failures {
                5
            } else {
                4
            }),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .areas(area);
        let scope = if !kind.is_private() && self.all_sources {
            "All authorized sources".to_owned()
        } else if let Some(owner) = &self.owner {
            let (task, runtime) =
                labels.evidence_owner(&owner.source, Some(&owner.session), owner.worker.as_deref());
            let scope = if owner.turn.is_some() {
                "Exact turn"
            } else if owner.worker.is_some() {
                "Selected worker"
            } else {
                "Selected session"
            };
            if task.split(" · ").any(|part| part == runtime.as_ref()) {
                format!("{} · {scope}", visible_text(task))
            } else {
                format!(
                    "{} · {} · {scope}",
                    visible_text(task),
                    visible_text(&runtime)
                )
            }
        } else {
            "Select a session or turn for private searches".into()
        };
        if self.needs_worker_turn() {
            let (turns, more) = self
                .worker_turns
                .as_ref()
                .map_or((&[][..], false), |state| {
                    (
                        state.turns.as_slice(),
                        state.has_more && state.next_before.is_some(),
                    )
                });
            let action = if self.recorded_failures {
                crate::keymap::RECORDED_FAILURES_LABEL
            } else {
                kind.label()
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled("Choose a recorded turn", heading_style()),
                    Line::from(format!(
                        "Worker: {}",
                        visible_text(
                            self.owner
                                .as_ref()
                                .and_then(|owner| owner.worker.as_deref())
                                .unwrap_or_default()
                        )
                    )),
                    Line::from(scope),
                    Line::styled(action, label_style()),
                ])
                .style(surface(theme::palette().surface)),
                header,
            );
            crate::render_turn_picker(
                frame,
                turns,
                &mut self.selection,
                None,
                body,
                " Worker turns ",
            );
            if turns.is_empty() {
                let message = if loading && self.worker_turns.is_none() {
                    "Loading recorded worker turns…"
                } else if loading {
                    "Loading older worker turns…"
                } else if self.worker_turns.is_some() && more {
                    "No recorded turns on this page. PgDn checks older worker evidence."
                } else if self.worker_turns.is_some() {
                    "No recorded turns in this worker's evidence page."
                } else {
                    "Recorded turns could not be loaded for this worker."
                };
                frame.render_widget(
                    Paragraph::new(message).wrap(Wrap { trim: true }),
                    panel(" Worker turns ").inner(body),
                );
            }
            let coverage = if more {
                "Only recent worker evidence was checked for turns. PgDn loads older turns."
            } else {
                "Worker records without a turn are outside this search."
            };
            let keys = if loading {
                "Esc back".to_owned()
            } else {
                let mut keys = String::new();
                if !turns.is_empty() {
                    keys.push_str("↑↓ select · Enter choose turn");
                }
                if more {
                    if !keys.is_empty() {
                        keys.push_str(" · ");
                    }
                    keys.push_str("PgDn older turns");
                }
                if !keys.is_empty() {
                    keys.push_str(" · ");
                }
                keys.push_str("Esc back");
                keys
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled(
                        status.map_or_else(|| coverage.into(), visible_text),
                        theme::muted(),
                    ),
                    crate::components::legend(&keys, footer),
                ])
                .wrap(Wrap { trim: true }),
                footer,
            );
            return;
        }
        // Recorded failures lead with scope and the latest failed action; no
        // category lecture or introductory Enter step.
        let header_lines = if kind == InvestigationKind::Failures {
            let latest = self.page.as_ref().and_then(|page| {
                page.rows
                    .iter()
                    .max_by_key(|row| row.position.observed_at_unix_ns)
            });
            let (latest_line, incident_line) = if let Some(row) = latest {
                let action = self
                    .failure_incident_for_position(&row.position)
                    .map(|incident| incident.operation.as_str())
                    .filter(|operation| !operation.is_empty())
                    .or(row.action.as_deref())
                    .map(visible_text);
                let action = action
                    .map(|action| format!(" · {action}"))
                    .unwrap_or_default();
                let latest_line = format!(
                    "Latest  {}{action} · {}",
                    visible_text(row.label),
                    time_format::timestamp(row.position.observed_at_unix_ns)
                );
                let incident_line = self
                    .failure_incident_for_position(&row.position)
                    .map(failure_incident_line)
                    .unwrap_or_default();
                (latest_line, incident_line)
            } else if loading {
                ("Latest  Searching retained failures…".into(), String::new())
            } else {
                (
                    "No recorded failure on this loaded page".into(),
                    String::new(),
                )
            };
            vec![
                Line::styled(
                    if self.recorded_failures {
                        crate::keymap::RECORDED_FAILURES_LABEL
                    } else {
                        "Recorded failures"
                    },
                    heading_style(),
                ),
                Line::from(scope),
                Line::styled(latest_line, label_style()),
                Line::styled(incident_line, theme::muted()),
            ]
        } else {
            let query = if kind.is_private() {
                crate::components::field("Query", &self.query, kind.hint(), true, area.width)
            } else {
                Line::styled(kind.hint(), label_style())
            };
            vec![
                Line::styled("Investigate retained history", heading_style()),
                Line::from(vec![
                    Span::styled(kind.label(), heading_style()),
                    Span::raw("  ·  Tab mode"),
                ]),
                Line::from(scope),
                query,
            ]
        };
        frame.render_widget(
            Paragraph::new(header_lines)
                .wrap(Wrap { trim: true })
                .style(surface(theme::palette().surface)),
            header,
        );
        let failure_mode = kind == InvestigationKind::Failures;
        let mut seen_incidents = BTreeSet::new();
        let items = self
            .page
            .iter()
            .flat_map(|page| page.rows.iter())
            .map(|row| {
                let (task, runtime) = row.owner(labels);
                if !failure_mode {
                    return ListItem::new(vec![
                        Line::from(format!("{} · {}", row.label, row.action_text())),
                        Line::styled(
                            format!(
                                "{} · {}",
                                visible_text(&runtime),
                                time_format::timestamp(row.position.observed_at_unix_ns)
                            ),
                            label_style(),
                        ),
                        Line::from(visible_text(task)),
                    ]);
                }
                let incident = self.failure_incident_for_position(&row.position);
                let action = row
                    .action
                    .as_deref()
                    .filter(|action| !action.is_empty())
                    .map(visible_text)
                    .or_else(|| {
                        incident
                            .map(|incident| visible_text(&incident.operation))
                            .filter(|operation| !operation.is_empty())
                    });
                let first = action.map_or_else(
                    || visible_text(row.label),
                    |action| format!("{} · {action}", visible_text(row.label)),
                );
                let recovery = match incident.map(|incident| incident.state) {
                    Some(FailureRecoveryState::Recovered) => " · Recovered",
                    Some(FailureRecoveryState::Unresolved) => " · Unresolved",
                    _ => "",
                };
                let mut lines = vec![
                    Line::from(first),
                    Line::styled(
                        format!(
                            "{} · {}{recovery}",
                            visible_text(&runtime),
                            time_format::timestamp(row.position.observed_at_unix_ns)
                        ),
                        label_style(),
                    ),
                    Line::from(visible_text(task)),
                ];
                if let Some(incident) = incident
                    && seen_incidents.insert(incident.incident_id.clone())
                {
                    if !incident.causes.is_empty() {
                        lines.push(Line::styled(
                            format!(
                                "Cause  {}",
                                incident
                                    .causes
                                    .iter()
                                    .map(|cause| visible_text(cause))
                                    .collect::<Vec<_>>()
                                    .join(" · ")
                            ),
                            label_style(),
                        ));
                    }
                    if incident.state == FailureRecoveryState::Recovered {
                        let recovered_at = incident
                            .recovered_at_unix_ns
                            .filter(|time| *time != 0)
                            .map(|time| format!(" · {}", time_format::timestamp(time)))
                            .unwrap_or_default();
                        lines.push(Line::styled(
                            format!(
                                "Recovered  later comparable pass in the same scope{recovered_at}"
                            ),
                            label_style(),
                        ));
                    } else if incident.state == FailureRecoveryState::Unresolved {
                        lines.push(Line::styled(
                            "Unresolved  no later comparable pass in this scope",
                            label_style(),
                        ));
                    }
                }
                ListItem::new(lines)
            });
        let block = panel(" Evidence metadata ");
        let inner = block.inner(body);
        frame.render_stateful_widget(
            List::new(items)
                .block(block)
                .highlight_symbol("› ")
                .highlight_style(crate::selection_style()),
            body,
            &mut self.selection,
        );
        if self.page.as_ref().is_none_or(|page| page.rows.is_empty()) {
            let empty = if loading {
                "Searching retained evidence…"
            } else {
                match self.page.as_ref() {
                    Some(page) if page.failure_mode.is_some() && page.next_cursor.is_some() => {
                        "No failures on this page. PgDn searches older history."
                    }
                    Some(page) if page.failure_mode == Some(RetainedFindingMode::Projected) => {
                        "No failures in the remaining retained scope."
                    }
                    Some(page) if page.failure_mode == Some(RetainedFindingMode::BoundedScan) => {
                        "No failures on this page. Observation scan exhausted."
                    }
                    Some(_) => "No matches on this bounded page.",
                    None if failure_mode => "No failure results loaded.",
                    None => "Press Enter to search.",
                }
            };
            let text = if loading || self.needs_worker_turn() {
                empty.to_owned()
            } else {
                format!(
                    "{empty}\nCollection limit · latest 10 sessions per runtime updated within 48 hours; opening saved history does not start collection."
                )
            };
            frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), inner);
        }
        let coverage = self.page.as_ref().map(|page| {
            let mut text = match page.failure_mode {
                Some(RetainedFindingMode::Projected) => {
                    format!("{} recorded matches", page.rows.len())
                }
                Some(RetainedFindingMode::BoundedScan) => format!(
                    "{} matches / {} scanned · may include older revisions",
                    page.rows.len(),
                    page.inspected
                ),
                None => format!("{} matches / {} inspected", page.rows.len(), page.inspected),
            };
            if let Some(verified) = page.verified {
                text.push_str(&format!(
                    " · {verified} verified / {} unavailable",
                    page.unavailable
                ));
            }
            text
        });
        let status = status
            .map(visible_text)
            .or_else(|| loading.then(|| "Searching retained evidence…".into()))
            .or(coverage)
            .unwrap_or_else(|| "Bounded retained evidence · page-local results".into());
        let page_status = self.page.as_ref().map_or_else(String::new, |page| {
            format!(
                "Page {}{}",
                self.page_number,
                if page.next_cursor.is_none() {
                    " · end of scope"
                } else {
                    " · page-local"
                }
            )
        });
        let scope_hint = if self.can_toggle_scope() {
            " · s scope"
        } else {
            ""
        };
        let mut paging = String::new();
        if !self.previous.is_empty() {
            paging.push_str(" · PgUp previous");
        }
        if self
            .page
            .as_ref()
            .is_some_and(|page| page.next_cursor.is_some())
        {
            paging.push_str(" · PgDn more");
        }
        let enter = if self
            .selected_row()
            .is_some_and(|row| row.source_reference.is_some())
        {
            "Enter open source"
        } else if self.kind == InvestigationKind::Failures {
            ""
        } else {
            "Enter search"
        };
        let references = match (self.selected_row().is_some(), kind.is_private()) {
            (true, true) => " · F3 refs",
            (true, false) => " · # refs",
            (false, _) => "",
        };
        let mut key_parts = Vec::new();
        for part in [enter, references, scope_hint, paging.as_str()] {
            let part = part.trim_start_matches(" · ").trim();
            if !part.is_empty() {
                key_parts.push(part.to_owned());
            }
        }
        key_parts.push("Esc back".into());
        let keys = key_parts.join(" · ");
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(status, crate::theme::muted()),
                crate::components::legend(&keys, footer),
                Line::styled(page_status, crate::theme::muted()),
            ])
            .wrap(Wrap { trim: true }),
            footer,
        );
    }
}

impl InvestigationMatch {
    fn owner<'a>(&self, labels: &'a CatalogLabels) -> (&'a str, std::borrow::Cow<'a, str>) {
        labels.evidence_owner(
            &self.position.harness_id,
            self.session.as_deref(),
            self.worker.as_deref(),
        )
    }

    fn action_text(&self) -> String {
        self.action
            .as_deref()
            .map_or_else(|| "Action not reported".into(), visible_text)
    }
}

fn failure_incident_line(incident: &FailureIncidentView) -> String {
    let mut parts = Vec::new();
    match incident.state {
        FailureRecoveryState::Recovered => {
            let recovered_at = incident
                .recovered_at_unix_ns
                .filter(|time| *time != 0)
                .map(|time| format!(" · {}", time_format::timestamp(time)))
                .unwrap_or_default();
            parts.push(format!(
                "Recovery  Recovered by later comparable pass{recovered_at}"
            ));
        }
        FailureRecoveryState::Unresolved => {
            parts.push("Recovery  Unresolved · no later comparable pass recorded".into());
        }
        FailureRecoveryState::NotTracked => {}
    }
    if !incident.causes.is_empty() {
        parts.push(format!(
            "Cause  {}",
            incident
                .causes
                .iter()
                .map(|cause| visible_text(cause))
                .collect::<Vec<_>>()
                .join(" · ")
        ));
    }
    parts.join(" · ")
}

fn draw_references(
    frame: &mut Frame,
    row: &InvestigationMatch,
    incident: Option<&FailureIncidentView>,
    labels: &CatalogLabels,
    scroll: u16,
) -> u16 {
    let [body, footer] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(frame.area());
    let block = panel(" References ");
    let inner = block.inner(body);
    let (task, runtime) = row.owner(labels);
    let position = &row.position;
    let mut fields = vec![
        ("Task", visible_text(task)),
        ("Runtime", visible_text(&runtime)),
        (
            "Observed",
            time_format::timestamp(position.observed_at_unix_ns),
        ),
        ("Result", format!("{} · {}", row.label, row.action_text())),
        ("Source", visible_text(&position.harness_id)),
        ("Event", visible_text(&position.event_id)),
        ("Revision", position.revision.to_string()),
        ("Snapshot", position.snapshot_id.to_string()),
        ("Observed Unix ns", position.observed_at_unix_ns.to_string()),
    ];
    for (label, value) in [
        ("Session", row.session.as_deref()),
        ("Turn", row.turn.as_deref()),
        ("Worker", row.worker.as_deref()),
        ("Operation", row.operation.as_deref()),
    ] {
        fields.extend(value.map(|value| (label, visible_text(value))));
    }
    if let Some(incident) = incident {
        if row.operation.is_none() && !incident.operation.is_empty() {
            fields.push(("Incident operation", visible_text(&incident.operation)));
        }
        if !incident.causes.is_empty() {
            fields.push((
                "Causes",
                incident
                    .causes
                    .iter()
                    .map(|cause| visible_text(cause))
                    .collect::<Vec<_>>()
                    .join(" · "),
            ));
        }
        match incident.state {
            FailureRecoveryState::Recovered => {
                fields.push(("Recovery", "Recovered by later comparable pass".into()));
                if let Some(time) = incident.recovered_at_unix_ns.filter(|time| *time != 0) {
                    fields.push(("Recovered at", time_format::timestamp(time)));
                }
            }
            FailureRecoveryState::Unresolved => fields.push((
                "Recovery",
                "Unresolved · no later comparable pass recorded".into(),
            )),
            FailureRecoveryState::NotTracked => {}
        }
    }
    let lines: Vec<_> = fields
        .into_iter()
        .flat_map(|(label, value)| {
            crate::wrap_display_width(&format!("{label}  {value}"), usize::from(inner.width))
        })
        .collect();
    let max_scroll = lines.len().saturating_sub(usize::from(inner.height)) as u16;
    frame.render_widget(
        Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>())
            .scroll((scroll.min(max_scroll), 0))
            .block(block),
        body,
    );
    frame.render_widget(
        Paragraph::new(crate::components::legend("↑↓ scroll · Esc results", footer)),
        footer,
    );
    max_scroll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ratatui::{Terminal, backend::TestBackend};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn matched(event: &str) -> InvestigationMatch {
        InvestigationMatch {
            position: ObservationPosition {
                observed_at_unix_ns: 1,
                harness_id: "harness.fixture".into(),
                event_id: event.into(),
                revision: 0,
                snapshot_id: 0.into(),
            },
            session: Some("session".into()),
            turn: None,
            worker: None,
            operation: None,
            label: "Recorded failure",
            action: None,
            source_reference: None,
        }
    }

    fn page(events: &[&str], next: Option<&str>) -> InvestigationPage {
        InvestigationPage {
            rows: events.iter().map(|event| matched(event)).collect(),
            history_identity: Some("history".into()),
            snapshot_id: 0.into(),
            inspected: 5,
            verified: None,
            unavailable: 0,
            next_cursor: next.map(str::to_owned),
            failure_mode: None,
            failure_incidents: Vec::new(),
        }
    }

    fn screen(investigation: &mut Investigation, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| investigation.draw(frame, false, None, &CatalogLabels::default()))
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
    fn empty_failure_scan_offers_continuation_and_distinguishes_exhaustion() {
        let mut investigation = Investigation::new(
            None,
            Some("history".into()),
            Some(0.into()),
            InvestigationKind::Failures,
        );
        let mut partial = page(&[], Some("older"));
        partial.failure_mode = Some(RetainedFindingMode::BoundedScan);
        investigation.apply(partial);
        let text = screen(&mut investigation, 60, 18);
        assert!(text.contains("PgDn searches older history"), "{text}");
        assert!(text.contains("0 matches / 5 scanned"), "{text}");
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("latest 10 sessions per runtime"),
            "{text}"
        );
        assert!(
            normalized.contains("opening saved history does not start collection"),
            "{text}"
        );
        assert!(matches!(
            investigation.key(key(KeyCode::PageDown), false),
            InvestigationInput::Read(request) if request.cursor.as_deref() == Some("older")
        ));

        let mut exhausted = page(&[], None);
        exhausted.failure_mode = Some(RetainedFindingMode::BoundedScan);
        investigation.apply(exhausted);
        let text = screen(&mut investigation, 60, 18);
        assert!(text.contains("Observation scan exhausted"), "{text}");
        assert!(!text.contains("PgDn more"), "{text}");
    }

    #[test]
    fn paging_keeps_the_bounded_query_and_can_return_to_the_previous_page() {
        let mut investigation = Investigation::new(
            None,
            Some("history".into()),
            Some(0.into()),
            InvestigationKind::Failures,
        );
        let InvestigationInput::Read(request) = investigation.key(key(KeyCode::Enter), false)
        else {
            panic!("Enter should request the first failures page");
        };
        assert_eq!(request.kind, InvestigationKind::Failures);
        assert_eq!(request.cursor, None);
        investigation.apply(page(&["failure-a"], Some("cursor-1")));
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let text = screen(&mut investigation, width, height);
            for marker in [
                "Page 1",
                "1 matches / 5 inspected",
                "PgDn more",
                "page-local",
            ] {
                assert!(text.contains(marker), "{width}×{height}: {marker}\n{text}");
            }
            assert!(!text.contains("PgUp previous"));
        }

        let InvestigationInput::Read(request) = investigation.key(key(KeyCode::PageDown), false)
        else {
            panic!("PageDown should read the older bounded page");
        };
        assert_eq!(request.cursor.as_deref(), Some("cursor-1"));
        investigation.apply(page(&["failure-b"], None));
        let text = screen(&mut investigation, 80, 24);
        for marker in [
            "Page 2",
            "Recorded failure",
            "PgUp previous",
            "end of scope",
        ] {
            assert!(text.contains(marker), "{marker}\n{text}");
        }
        investigation.key(key(KeyCode::Char('#')), false);
        assert!(screen(&mut investigation, 60, 18).contains("Event  failure-b"));
        assert!(matches!(
            investigation.key(key(KeyCode::Esc), false),
            InvestigationInput::Handled
        ));
        assert_eq!(investigation.selection.selected(), Some(0));

        assert!(matches!(
            investigation.key(key(KeyCode::PageUp), false),
            InvestigationInput::Handled
        ));
        let text = screen(&mut investigation, 80, 24);
        assert!(
            text.contains("Page 1")
                && investigation.selected_row().unwrap().position.event_id == "failure-a",
            "{text}"
        );
        assert!(text.contains("PgDn more") && !text.contains("PgUp previous"));
        assert_eq!(investigation.selection.selected(), Some(0));
        // The boundary is explicit: no further PageUp.
        assert!(matches!(
            investigation.key(key(KeyCode::PageUp), false),
            InvestigationInput::Handled
        ));
        assert!(screen(&mut investigation, 80, 24).contains("Page 1"));
    }

    #[test]
    fn worker_turn_chooser_isolates_turns_until_a_turn_is_chosen() {
        let binding = LocalHistoryFile {
            identity: [9; 32],
            version: [4; 32],
        };
        let mut investigation = Investigation::recorded_failures(
            WorkAnchor {
                source: "harness.pi".into(),
                session: "worker-session".into(),
                turn: None,
                worker: Some("worker-1".into()),
            },
            Some("history".into()),
            0.into(),
            Some(binding),
        );
        assert!(investigation.initial_failure_read().is_none());
        let Some(WorkCommand::InvestigationTurns {
            owner,
            selected_history,
            before,
            ..
        }) = investigation.worker_turn_request()
        else {
            panic!("worker turn chooser request missing");
        };
        assert_eq!(owner.worker.as_deref(), Some("worker-1"));
        assert_eq!(before, None);
        assert!(
            matches!(selected_history, Some(SelectedHistory { local_file: Some(file) }) if file == binding)
        );
        for (width, height) in [(60, 18), (80, 24)] {
            let text = screen(&mut investigation, width, height);
            assert!(
                text.contains("Choose a recorded turn"),
                "{width}×{height}: {text}"
            );
            assert!(
                text.contains("Recorded turns could not be loaded for this worker."),
                "{width}×{height}: {text}"
            );
            assert!(
                !text.contains("Bounded retained evidence"),
                "{width}×{height}: {text}"
            );
        }
        let turn = |worker: &str, id: &str| RecordedTurn {
            harness_id: "harness.pi".into(),
            session_id: "worker-session".into(),
            turn_id: id.into(),
            worker_id: Some(worker.into()),
            snapshot_id: 0.into(),
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let older = ObservationPosition {
            observed_at_unix_ns: 1,
            harness_id: "harness.pi".into(),
            event_id: "oldest-row".into(),
            revision: 0,
            snapshot_id: 0.into(),
        };
        investigation.apply_worker_turns(
            vec![turn("worker-2", "sibling-turn")],
            true,
            Some(older.clone()),
        );
        let text = screen(&mut investigation, 60, 18);
        assert!(
            text.contains("No recorded turns on this page.")
                && text.contains("PgDn checks older worker"),
            "{text}"
        );
        assert!(
            text.contains("Only recent worker evidence") && text.contains("loads older turns."),
            "{text}"
        );
        assert!(!text.contains("sibling-turn"));
        assert!(matches!(
            investigation.key(key(KeyCode::Enter), false),
            InvestigationInput::Handled
        ));
        let InvestigationInput::Turns(command) = investigation.key(key(KeyCode::PageDown), false)
        else {
            panic!("PageDown should request older worker turns");
        };
        assert!(matches!(
            *command,
            WorkCommand::InvestigationTurns {
                before: Some(cursor),
                selected_history: Some(SelectedHistory { local_file: Some(file) }),
                ..
            } if cursor == older && file == binding
        ));
        investigation.apply_worker_turns(vec![turn("worker-1", "chosen-turn")], false, None);
        assert!(matches!(
            investigation.key(key(KeyCode::Enter), false),
            InvestigationInput::Read(request)
                if request.owner
                    == Some(WorkAnchor {
                        source: "harness.pi".into(),
                        session: "worker-session".into(),
                        turn: Some("chosen-turn".into()),
                        worker: Some("worker-1".into()),
                    })
                    && request.selected_history.as_ref().and_then(|selected| selected.local_file)
                        == Some(binding)
        ));
    }

    #[test]
    fn worker_turn_chooser_appends_older_pages_without_duplicates() {
        let mut investigation = Investigation::recorded_failures(
            WorkAnchor {
                source: "harness.pi".into(),
                session: "worker-session".into(),
                turn: None,
                worker: Some("worker-1".into()),
            },
            Some("history".into()),
            0.into(),
            None,
        );
        let turn = |id: &str| RecordedTurn {
            harness_id: "harness.pi".into(),
            session_id: "worker-session".into(),
            turn_id: id.into(),
            worker_id: Some("worker-1".into()),
            snapshot_id: 0.into(),
            observed_at_unix_ns: 0,
            lifecycle: None,
        };
        let older = ObservationPosition {
            observed_at_unix_ns: 1,
            harness_id: "harness.pi".into(),
            event_id: "oldest-row".into(),
            revision: 0,
            snapshot_id: 0.into(),
        };
        investigation.apply_worker_turns(vec![turn("turn-new")], true, Some(older));
        assert!(screen(&mut investigation, 80, 24).contains("PgDn older turns"));
        investigation.apply_worker_turns(vec![turn("turn-new"), turn("turn-old")], false, None);
        let state = investigation.worker_turns.as_ref().unwrap();
        assert_eq!(
            state
                .turns
                .iter()
                .map(|turn| turn.turn_id.as_str())
                .collect::<Vec<_>>(),
            ["turn-new", "turn-old"]
        );
        assert!(!state.has_more && state.next_before.is_none());
        let text = screen(&mut investigation, 80, 24);
        assert!(
            text.contains("turn-new") && text.contains("turn-old"),
            "{text}"
        );
        assert!(!text.contains("PgDn older turns"), "{text}");
        assert!(text.contains("Worker records without a turn are outside this search."));
        assert!(matches!(
            investigation.key(key(KeyCode::PageDown), false),
            InvestigationInput::Handled
        ));
        investigation.apply_worker_turns(vec![], false, None);
        assert_eq!(investigation.worker_turns.as_ref().unwrap().turns.len(), 2);
    }

    #[test]
    fn paging_preserves_a_private_query_and_mode_across_pages() {
        let mut investigation = Investigation::new(
            None,
            Some("history".into()),
            Some(0.into()),
            InvestigationKind::Failures,
        );
        assert!(matches!(
            investigation.key(key(KeyCode::Tab), false),
            InvestigationInput::Edited
        ));
        for ch in "needle".chars() {
            assert!(matches!(
                investigation.key(key(KeyCode::Char(ch)), false),
                InvestigationInput::Edited
            ));
        }
        let InvestigationInput::Read(request) = investigation.key(key(KeyCode::Enter), false)
        else {
            panic!("Enter should run the exact private query");
        };
        assert_eq!(request.kind, InvestigationKind::Instruction);
        assert_eq!(request.query, "needle");
        investigation.apply(page(&["match-a"], Some("next")));
        let InvestigationInput::Read(request) = investigation.key(key(KeyCode::PageDown), false)
        else {
            panic!("PageDown should keep the same private query");
        };
        assert_eq!(request.kind, InvestigationKind::Instruction);
        assert_eq!(request.query, "needle");
        assert_eq!(request.cursor.as_deref(), Some("next"));
        investigation.apply(page(&["match-b"], None));
        assert!(screen(&mut investigation, 60, 18).contains("PgUp previous"));
        investigation.key(key(KeyCode::PageUp), false);
        investigation.key(key(KeyCode::F(3)), false);
        let text = screen(&mut investigation, 60, 18);
        assert!(
            text.contains("match-a") && !text.contains("match-b"),
            "{text}"
        );
        investigation.key(key(KeyCode::Esc), false);
        assert!(screen(&mut investigation, 60, 18).contains("F3 refs"));
        assert!(matches!(
            investigation.key(key(KeyCode::Char('#')), false),
            InvestigationInput::Edited
        ));
        let InvestigationInput::Read(request) = investigation.key(key(KeyCode::Enter), false)
        else {
            panic!("Enter should submit the edited query rather than reveal the old result");
        };
        assert_eq!(request.query, "needle#");
        assert!(matches!(
            investigation.key(key(KeyCode::Esc), false),
            InvestigationInput::Close
        ));
    }

    fn failure_row(
        event: &str,
        at: u64,
        label: &'static str,
        action: Option<&str>,
        source_ref: Option<&str>,
    ) -> InvestigationMatch {
        InvestigationMatch {
            position: ObservationPosition {
                observed_at_unix_ns: at,
                harness_id: "harness.fixture".into(),
                event_id: event.into(),
                revision: 0,
                snapshot_id: 0.into(),
            },
            session: Some("session".into()),
            turn: Some("turn".into()),
            worker: Some("worker".into()),
            operation: Some(format!("{event}-op")),
            label,
            action: action.map(str::to_owned),
            source_reference: source_ref.map(str::to_owned),
        }
    }

    fn incident_view(
        incident_id: &str,
        row: &InvestigationMatch,
        state: FailureRecoveryState,
        operation: &str,
        causes: &[&str],
        recovered_at_unix_ns: Option<u64>,
    ) -> FailureIncidentView {
        FailureIncidentView {
            incident_id: incident_id.into(),
            position: row.position.clone(),
            state,
            operation: operation.into(),
            causes: causes.iter().map(|cause| (*cause).to_owned()).collect(),
            recovered_at_unix_ns,
        }
    }

    #[test]
    fn investigation_failure_screen_opens_latest_failure_in_two_actions_with_scope_operation_time_and_cause()
     {
        let mut investigation = Investigation::recorded_failures(
            WorkAnchor {
                source: "harness.fixture".into(),
                session: "session".into(),
                turn: None,
                worker: None,
            },
            Some("history".into()),
            0.into(),
            None,
        );
        let Some(read) = investigation.initial_failure_read() else {
            panic!("N opens recent failures without an introductory Enter step");
        };
        assert_eq!(read.kind, InvestigationKind::Failures);
        let older = failure_row(
            "older-failure",
            10,
            "Tool failed",
            Some("shell"),
            Some("ref-old"),
        );
        let latest = failure_row(
            "latest-failure",
            20,
            "Check failed",
            Some("test"),
            Some("ref-new"),
        );
        investigation.apply(InvestigationPage {
            rows: vec![latest.clone(), older],
            history_identity: Some("history".into()),
            snapshot_id: 0.into(),
            inspected: 5,
            verified: None,
            unavailable: 0,
            next_cursor: None,
            failure_mode: None,
            failure_incidents: Vec::new(),
        });
        investigation.apply_failure_incidents(vec![incident_view(
            "incident-latest",
            &latest,
            FailureRecoveryState::Unresolved,
            "Check · test",
            &["Check test failed"],
            None,
        )]);
        for (width, height) in [(80, 24), (60, 18), (120, 36)] {
            let text = screen(&mut investigation, width, height);
            for marker in [
                "Recorded failures",
                "Latest  Check failed · Check · test · ",
                "Recovery  Unresolved · no later comparable pass recorded",
                "Cause  Check test failed",
                "Check failed · test",
            ] {
                assert!(text.contains(marker), "{width}x{height}: {marker}\n{text}");
            }
            if width >= 80 {
                assert!(text.contains("· Unresolved"), "{width}x{height}: {text}");
            }
            assert!(!text.contains("Press Enter to search"), "{text}");
            assert!(!text.contains("Reported lifecycle, tool, MCP"), "{text}");
            assert!(!text.contains("Action not reported"), "{text}");
        }
        assert!(matches!(
            investigation.key(key(KeyCode::Enter), false),
            InvestigationInput::Reveal { reference, .. } if reference == "ref-new"
        ));
    }

    #[test]
    fn investigation_failure_rows_surface_recovered_and_unresolved_without_invented_cause() {
        let recovered_row =
            failure_row("recovered-failure", 10, "Tool failed", Some("shell"), None);
        let unresolved_row =
            failure_row("unresolved-failure", 20, "Check failed", Some("test"), None);
        let mut investigation = Investigation::recorded_failures(
            WorkAnchor {
                source: "harness.fixture".into(),
                session: "session".into(),
                turn: Some("turn".into()),
                worker: Some("worker".into()),
            },
            Some("history".into()),
            0.into(),
            None,
        );
        investigation.apply(InvestigationPage {
            rows: vec![unresolved_row.clone(), recovered_row.clone()],
            history_identity: Some("history".into()),
            snapshot_id: 0.into(),
            inspected: 2,
            verified: None,
            unavailable: 0,
            next_cursor: None,
            failure_mode: None,
            failure_incidents: Vec::new(),
        });
        investigation.apply_failure_incidents(vec![
            incident_view(
                "incident-recovered",
                &recovered_row,
                FailureRecoveryState::Recovered,
                "Shell command",
                &["Shell command failed"],
                Some(30),
            ),
            incident_view(
                "incident-unresolved",
                &unresolved_row,
                FailureRecoveryState::Unresolved,
                "Check · test",
                &[],
                None,
            ),
        ]);
        let text = screen(&mut investigation, 120, 36);
        for marker in [
            "Recovered  later comparable pass in the same scope",
            "Unresolved  no later comparable pass in this scope",
            "Cause  Shell command failed",
        ] {
            assert!(text.contains(marker), "{marker}\n{text}");
        }
        assert_eq!(text.match_indices("Recovery  ").count(), 1);

        // The unresolved failure has no recorded cause, so no Cause line is
        // invented for it when shown alone.
        investigation.apply(InvestigationPage {
            rows: vec![unresolved_row.clone()],
            history_identity: Some("history".into()),
            snapshot_id: 0.into(),
            inspected: 1,
            verified: None,
            unavailable: 0,
            next_cursor: None,
            failure_mode: None,
            failure_incidents: Vec::new(),
        });
        let unresolved_only = screen(&mut investigation, 100, 26);
        assert!(unresolved_only.contains("Unresolved  no later comparable pass in this scope"));
        assert!(!unresolved_only.contains("Cause  "), "{unresolved_only}");
    }

    #[test]
    fn investigation_incident_metadata_binds_only_the_exact_position() {
        let mut investigation = Investigation::new(
            None,
            Some("history".into()),
            Some(0.into()),
            InvestigationKind::Failures,
        );
        let row = failure_row("failure-a", 20, "Check failed", Some("test"), Some("ref"));
        investigation.apply(page(&["failure-a"], None));
        let mut mismatched = incident_view(
            "other",
            &row,
            FailureRecoveryState::Recovered,
            "Check · test",
            &["Hidden"],
            Some(30),
        );
        mismatched.position.revision = 3;
        investigation.apply_failure_incidents(vec![mismatched]);
        investigation.selection = ListState::default().with_selected(Some(0));
        let text = screen(&mut investigation, 80, 24);
        assert!(!text.contains("Recovered"), "{text}");
        assert!(!text.contains("Hidden"), "{text}");
        assert!(!text.contains("Unresolved"), "{text}");
    }
}
