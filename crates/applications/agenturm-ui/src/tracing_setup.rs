//! Local tracing picker. A dedicated worker owns discovery and settings I/O.
use crate::{Block, Borders, Frame, Line, Modifier, Paragraph, Rect, Span, Style, theme};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::widgets::Clear;
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupIssue {
    CollectorDisconnected,
    PermissionDenied,
    UnsupportedVersion,
    EnvironmentConflict,
    SettingsChanged,
    Other,
}

#[derive(Clone, Debug)]
pub struct HarnessRow {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub upgrade: bool,
    pub available: bool,
    pub status: String,
    /// Safe local collector label (`loopback:port`) when one is configured.
    pub endpoint: Option<String>,
    /// Typed setup failure when the last check produced one.
    pub issue: Option<SetupIssue>,
}

/// Classify a setup failure message without exposing its raw contents.
pub fn classify_issue(status: &str) -> Option<SetupIssue> {
    let lower = status.to_ascii_lowercase();
    if lower.contains("collector unavailable") || lower.contains("collector disconnected") {
        Some(SetupIssue::CollectorDisconnected)
    } else if lower.contains("permission denied") {
        Some(SetupIssue::PermissionDenied)
    } else if lower.starts_with("verified with") || lower.contains("executable unavailable") {
        Some(SetupIssue::UnsupportedVersion)
    } else if lower.contains("existing telemetry environment") {
        Some(SetupIssue::EnvironmentConflict)
    } else if lower.contains("settings changed") {
        Some(SetupIssue::SettingsChanged)
    } else if status.is_empty()
        || status == "Off"
        || status.starts_with("Configured")
        || status.starts_with("Add metrics")
        || status.starts_with("Move to port")
    {
        None
    } else {
        Some(SetupIssue::Other)
    }
}

/// Accept only a loopback endpoint label; never echo arbitrary URLs or
/// configuration values into the diagnostics line.
fn safe_endpoint(endpoint: Option<&str>) -> Option<String> {
    let endpoint = endpoint?.trim();
    let (host, port) = endpoint.rsplit_once(':')?;
    let port: u16 = port.parse().ok().filter(|port| *port > 0)?;
    if host == "127.0.0.1" || host == "localhost" || host == "[::1]" {
        Some(format!("{host}:{port}"))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowState {
    Disabled,
    Configured,
    EnableOnApply,
    DisableOnApply,
    UpgradeOnApply,
    Disconnected,
    Denied,
    Unsupported,
    Conflict,
    NeedsReview,
}

impl RowState {
    fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Configured => "Configured",
            Self::EnableOnApply => "Enable on apply",
            Self::DisableOnApply => "Disable on apply",
            Self::UpgradeOnApply => "Upgrade on apply",
            Self::Disconnected => "Disconnected",
            Self::Denied => "Denied",
            Self::Unsupported => "Unsupported",
            Self::Conflict => "Conflict",
            Self::NeedsReview => "Needs attention",
        }
    }
}

fn effective_issue(row: &HarnessRow) -> Option<SetupIssue> {
    row.issue.or_else(|| classify_issue(&row.status))
}

fn row_state(row: &HarnessRow, desired: bool) -> RowState {
    match effective_issue(row) {
        Some(SetupIssue::CollectorDisconnected) => RowState::Disconnected,
        Some(SetupIssue::PermissionDenied) => RowState::Denied,
        Some(SetupIssue::UnsupportedVersion) => RowState::Unsupported,
        Some(SetupIssue::EnvironmentConflict) => RowState::Conflict,
        Some(SetupIssue::SettingsChanged | SetupIssue::Other) => RowState::NeedsReview,
        None if !row.available => RowState::Unsupported,
        None if row.enabled != desired => {
            if desired {
                if row.upgrade {
                    RowState::UpgradeOnApply
                } else {
                    RowState::EnableOnApply
                }
            } else {
                RowState::DisableOnApply
            }
        }
        None if row.enabled => RowState::Configured,
        None => RowState::Disabled,
    }
}

/// Affected source, consequence and safe next setup step for one row.
fn guidance(row: &HarnessRow, desired: bool) -> (RowState, String, &'static str) {
    let state = row_state(row, desired);
    let consequence = match state {
        RowState::Disabled => "Not exporting local traces or metrics".into(),
        RowState::Configured => "Exports to local collector after restart".into(),
        RowState::EnableOnApply => "Exports local telemetry after apply".into(),
        RowState::DisableOnApply => "Stops export; owned settings removed".into(),
        RowState::UpgradeOnApply => "Adds local metrics to trace setup".into(),
        RowState::Disconnected => "Collector unreachable; nothing was saved".into(),
        RowState::Denied => "Settings unreadable; nothing changed".into(),
        RowState::Unsupported => "Cannot export local telemetry".into(),
        RowState::Conflict => "Existing telemetry settings untouched".into(),
        RowState::NeedsReview => "Setup check failed; nothing changed".into(),
    };
    let next = match state {
        RowState::Disabled => "Space to select, Enter to apply",
        RowState::Configured => "Restart this harness to export",
        RowState::EnableOnApply => "Enter to apply, then restart harness",
        RowState::DisableOnApply => "Enter to apply",
        RowState::UpgradeOnApply => "Enter to apply, then restart harness",
        RowState::Disconnected => "Start collector or fix OTLP port, retry",
        RowState::Denied => "Fix settings permissions, then reopen",
        RowState::Unsupported => "Install supported version or another",
        RowState::Conflict => "Resolve telemetry config in harness",
        RowState::NeedsReview => "Press d for diagnostics, then reopen",
    };
    (state, consequence, next)
}

fn visible_text_name(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(48)
        .collect()
}

fn sanitized_diagnostic(row: &HarnessRow) -> String {
    let endpoint = safe_endpoint(row.endpoint.as_deref());
    let mut parts = Vec::new();
    match effective_issue(row) {
        Some(SetupIssue::CollectorDisconnected) => {
            let port = row
                .status
                .split("port ")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|port| port.parse::<u16>().ok())
                .or_else(|| {
                    endpoint
                        .as_deref()
                        .and_then(|value| value.rsplit_once(':'))
                        .and_then(|(_, port)| port.parse().ok())
                });
            parts.push(match (endpoint.is_some(), port) {
                (true, _) => "Collector disconnected".into(),
                (false, Some(port)) => format!("Collector disconnected · port {port}"),
                (false, None) => "Collector disconnected".into(),
            });
        }
        Some(SetupIssue::PermissionDenied) => {
            parts.push("Permission denied for harness settings".into());
        }
        Some(SetupIssue::UnsupportedVersion) => {
            let version = row.status.strip_prefix("Verified with ").filter(|value| {
                !value.is_empty()
                    && value.len() <= 16
                    && value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            });
            parts.push(match version {
                Some(version) => format!("Requires harness version {version}"),
                None => "Harness executable is unavailable for verified setup".into(),
            });
        }
        Some(SetupIssue::EnvironmentConflict) => {
            parts.push("Existing telemetry environment set (values hidden)".into());
        }
        Some(SetupIssue::SettingsChanged) => {
            parts.push("Settings changed while applying; reopen".into());
        }
        Some(SetupIssue::Other) => {
            parts.push("Setup failed; raw error and configuration hidden".into());
        }
        None => parts.push(match row_state(row, row.enabled) {
            RowState::Disabled => "Not configured (disabled)".into(),
            _ => "Local export configured; restart harness to load settings".into(),
        }),
    }
    if let Some(endpoint) = endpoint {
        parts.push(endpoint);
    }
    parts.join(" · ")
}
pub trait Setup: Send {
    fn first_launch(&self) -> bool;
    fn remember(&self) -> Result<(), String>;
    fn list(&self) -> Vec<HarnessRow>;
    fn apply(&self, id: &str, enabled: bool) -> Result<HarnessRow, String>;
}
enum Command {
    List(u64),
    Offer,
    Apply(Vec<(String, bool)>),
    Skip,
}
enum Reply {
    Offer,
    Rows(u64, Vec<HarnessRow>),
    Applied(
        Vec<(String, Result<HarnessRow, String>)>,
        Result<(), String>,
    ),
    Skipped(Result<(), String>),
}
#[derive(PartialEq)]
enum Page {
    Closed,
    Offer,
    Loading,
    List,
    Saving,
}
pub(crate) struct Picker {
    command: mpsc::Sender<Command>,
    replies: mpsc::Receiver<Reply>,
    page: Page,
    rows: Vec<(HarnessRow, bool)>,
    cursor: usize,
    first: usize,
    bounds: Rect,
    message: Option<String>,
    saved: bool,
    generation: u64,
    select_available: bool,
    offer_requested: bool,
    diagnostics: bool,
}
impl Picker {
    pub(crate) fn start<'s>(scope: &'s std::thread::Scope<'s, '_>, setup: Box<dyn Setup>) -> Self {
        let (command, requests) = mpsc::channel();
        let (send, replies) = mpsc::channel();
        scope.spawn(move || {
            for request in requests {
                let reply = match request {
                    Command::List(gen_id) => Reply::Rows(gen_id, setup.list()),
                    Command::Offer => {
                        if setup.first_launch() {
                            let _ = send.send(Reply::Offer);
                        }
                        continue;
                    }
                    Command::Skip => Reply::Skipped(setup.remember()),
                    Command::Apply(changes) => {
                        let results: Vec<_> = changes
                            .into_iter()
                            .map(|(id, desired)| {
                                let result = setup.apply(&id, desired);
                                (id, result)
                            })
                            .collect();
                        let preference = if results.iter().all(|(_, result)| result.is_ok()) {
                            setup.remember()
                        } else {
                            Ok(())
                        };
                        Reply::Applied(results, preference)
                    }
                };
                if send.send(reply).is_err() {
                    break;
                }
            }
        });
        Self {
            command,
            replies,
            page: Page::Closed,
            rows: vec![],
            cursor: 0,
            first: 0,
            bounds: Rect::default(),
            message: None,
            saved: false,
            generation: 0,
            select_available: false,
            offer_requested: false,
            diagnostics: false,
        }
    }
    pub(crate) fn active(&self) -> bool {
        self.page != Page::Closed
    }
    /// Ask the worker once whether this launch still needs the optional
    /// first-launch tracing offer. Startup never calls this automatically;
    /// the caller waits until useful status/content has been presented.
    pub(crate) fn offer(&mut self) {
        if !self.offer_requested {
            self.offer_requested = true;
            let _ = self.command.send(Command::Offer);
        }
    }
    pub(crate) fn open(&mut self) {
        self.message = None;
        self.diagnostics = false;
        self.cursor = 0;
        self.first = 0;
        self.select_available = self.page == Page::Offer;
        self.page = Page::Loading;
        self.generation = self.generation.wrapping_add(1);
        self.saved = false;
        let _ = self.command.send(Command::List(self.generation));
    }
    pub(crate) fn poll(&mut self) -> bool {
        let Ok(reply) = self.replies.try_recv() else {
            return false;
        };
        match reply {
            Reply::Offer if !self.active() => {
                self.cursor = 0;
                self.page = Page::Offer;
            }
            Reply::Rows(id, rows) if self.page == Page::Loading && id == self.generation => {
                self.rows = rows
                    .into_iter()
                    .map(|row| {
                        let desired = row.enabled || (self.select_available && row.available);
                        (row, desired)
                    })
                    .collect();
                self.page = Page::List;
            }
            Reply::Skipped(Ok(())) => self.page = Page::Closed,
            Reply::Skipped(Err(error)) => {
                self.message = Some(error);
                self.page = Page::Offer;
            }
            Reply::Applied(results, preference) => {
                let mut failed = false;
                for (id, result) in results {
                    if let Some((row, desired)) = self.rows.iter_mut().find(|(r, _)| r.id == id) {
                        match result {
                            Ok(current) => {
                                *row = current;
                                failed |= row.enabled != *desired;
                            }
                            Err(error) => {
                                row.issue = classify_issue(&error);
                                row.status = "Setup step failed".into();
                                failed = true;
                            }
                        }
                    }
                }
                self.saved = preference.is_ok() && !failed;
                self.message = Some(match preference {
                    Err(err) => err,
                    Ok(()) if failed => "Check rows below · Enter to retry".into(),
                    Ok(()) => "Saved · restart selected harnesses for traces and metrics".into(),
                });
                self.page = Page::List;
            }
            _ => {}
        }
        true
    }
    fn skip(&mut self) {
        self.page = Page::Saving;
        let _ = self.command.send(Command::Skip);
    }
    fn apply(&mut self) {
        let changes: Vec<_> = self
            .rows
            .iter()
            .filter(|(row, desired)| row.enabled != *desired || (row.upgrade && *desired))
            .map(|(row, desired)| (row.id.clone(), *desired))
            .collect();
        if changes.is_empty() && self.saved {
            self.page = Page::Closed;
            return;
        }
        if changes.is_empty() {
            self.skip();
            return;
        }
        self.page = Page::Saving;
        let _ = self.command.send(Command::Apply(changes));
    }
    fn toggle(&mut self) {
        if let Some((row, desired)) = self.rows.get_mut(self.cursor)
            && row.available
        {
            *desired = !*desired;
            self.saved = false;
            self.message = None;
        }
    }
    pub(crate) fn handles_key(&self, key: KeyEvent) -> bool {
        let interrupt = key
            .modifiers
            .contains(crossterm::event::KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c');
        let quit = self.page == Page::Offer && key.code == KeyCode::Char('q');
        self.active() && !interrupt && !quit
    }
    pub(crate) fn key(&mut self, key: KeyEvent) {
        match (&self.page, key.code) {
            (Page::Offer, KeyCode::Char('s' | 'S')) => self.skip(),
            (Page::Offer, KeyCode::Esc) => self.page = Page::Closed,
            (Page::Offer, KeyCode::Left | KeyCode::Right | KeyCode::Tab) => {
                self.cursor = 1 - self.cursor
            }
            (Page::Offer, KeyCode::Enter) if self.cursor == 1 => self.skip(),
            (Page::Offer, KeyCode::Char('e' | 'E') | KeyCode::Enter) => self.open(),
            (Page::List | Page::Loading, KeyCode::Esc | KeyCode::Char('q')) => {
                self.page = Page::Closed
            }
            (Page::List, KeyCode::Up | KeyCode::Char('k')) => {
                self.cursor = self.cursor.saturating_sub(1)
            }
            (Page::List, KeyCode::Down | KeyCode::Char('j')) => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1))
            }
            (Page::List, KeyCode::Char(' ')) => self.toggle(),
            (Page::List, KeyCode::Char('d' | 'D')) if !self.rows.is_empty() => {
                self.diagnostics = !self.diagnostics;
            }
            (Page::List, KeyCode::Enter) => self.apply(),
            _ => {}
        }
    }
    pub(crate) fn mouse(&mut self, event: MouseEvent) {
        if event.kind != MouseEventKind::Down(MouseButton::Left)
            || !self.bounds.contains((event.column, event.row).into())
        {
            return;
        }
        let x = event.column - self.bounds.x;
        let y = event.row - self.bounds.y;
        match self.page {
            Page::Offer if y == 4 && (2..12).contains(&x) => self.open(),
            Page::Offer if y == 4 && (13..23).contains(&x) => self.skip(),
            Page::List if y >= 2 && y < self.bounds.height.saturating_sub(2) => {
                let i = self.first + usize::from(y - 2);
                if i < self.rows.len() {
                    self.cursor = i;
                    self.toggle();
                }
            }
            Page::List if y == self.bounds.height.saturating_sub(2) => {
                if self.saved || self.rows.is_empty() {
                    if (2..13).contains(&x) {
                        self.apply();
                    }
                } else {
                    match x {
                        2..=14 => self.toggle(),
                        19..=30 => self.apply(),
                        34..=45 => self.page = Page::Closed,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    pub(crate) fn draw(&mut self, frame: &mut Frame<'_>) {
        if !self.active() {
            return;
        }
        let colors = theme::palette();
        let screen = frame.area();
        let width = screen.width.min(68);
        let height = screen.height.min(if self.page == Page::List {
            let details = if self.rows.is_empty() {
                0
            } else if self.diagnostics {
                1
            } else {
                0
            };
            // title + rows + two guidance lines + optional diagnostic + footer
            (self.rows.len() as u16 + 5 + details).max(7)
        } else {
            7
        });
        let area = Rect::new(
            (screen.width - width) / 2,
            (screen.height - height) / 2,
            width,
            height,
        );
        self.bounds = area;
        frame.render_widget(Clear, area);
        let colors_enabled = crate::colors();
        let panel = if colors_enabled {
            Style::default().bg(colors.panel).fg(colors.text)
        } else {
            Style::default()
        };
        let focus = if colors_enabled {
            panel.fg(colors.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        let muted = if colors_enabled {
            panel.fg(colors.muted)
        } else {
            Style::default().add_modifier(Modifier::DIM)
        };
        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .title(" Local tracing ")
                .border_style(if colors_enabled {
                    panel.fg(colors.primary)
                } else {
                    Style::default()
                })
                .style(panel),
            area,
        );
        let mut lines = vec![];
        match self.page {
            Page::Offer => {
                lines.push(Line::styled(
                    "Enable local OpenTelemetry tracing for your agents?",
                    focus,
                ));
                lines.push(Line::from(
                    "Agenturm can set up local traces and metrics for you.",
                ));
                lines.push(Line::styled(self.message.as_deref().unwrap_or(""), muted));
                lines.push(Line::from(vec![
                    Span::styled(
                        " [E]nable ",
                        if self.cursor == 0 {
                            focus.reversed()
                        } else {
                            muted
                        },
                    ),
                    Span::raw(" "),
                    Span::styled(
                        " [S]kip ",
                        if self.cursor == 1 {
                            focus.reversed()
                        } else {
                            muted
                        },
                    ),
                    Span::styled("    Esc Later   q Quit", muted),
                ]));
            }
            Page::Loading => lines.push(Line::from("Looking for local harnesses…")),
            Page::Saving => lines.push(Line::from("Saving tracing settings…")),
            Page::List => {
                lines.push(Line::styled(
                    self.message
                        .as_deref()
                        .unwrap_or("Choose harnesses for local traces and metrics"),
                    focus,
                ));
                let has_rows = !self.rows.is_empty();
                let diagnostics = has_rows && self.diagnostics;
                let reserved = 1 + usize::from(has_rows) * 3 + usize::from(diagnostics) + 1;
                let inner_height = usize::from(height.saturating_sub(2));
                let visible = inner_height.saturating_sub(reserved).max(1);
                self.first = self
                    .first
                    .min(self.cursor)
                    .max((self.cursor + 1).saturating_sub(visible));
                for (i, (row, desired)) in
                    self.rows.iter().enumerate().skip(self.first).take(visible)
                {
                    let mark = if !row.available && effective_issue(row).is_none() {
                        " – "
                    } else if *desired {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    let state = row_state(row, *desired);
                    lines.push(Line::styled(
                        format!(
                            "{mark} {:<12} · {}",
                            visible_text_name(&row.name),
                            state.label()
                        ),
                        if i == self.cursor {
                            focus.reversed()
                        } else {
                            panel
                        },
                    ));
                }
                if !has_rows {
                    lines.push(Line::styled("No harnesses detected", muted));
                } else if let Some((row, desired)) = self.rows.get(self.cursor) {
                    let (_, consequence, next) = guidance(row, *desired);
                    lines.push(Line::styled(format!("Consequence · {consequence}"), muted));
                    lines.push(Line::styled(format!("Next step · {next}"), muted));
                    if diagnostics {
                        lines.push(Line::styled(
                            format!("Diag · {}", sanitized_diagnostic(row)),
                            muted,
                        ));
                    }
                }
                while lines.len() + 1 < inner_height {
                    lines.push(Line::default());
                }
                let footer = if !has_rows || self.saved {
                    "Enter  Done"
                } else if diagnostics {
                    "Space  Toggle    Enter  Apply    d  Hide details    Esc  Cancel"
                } else {
                    "Space  Toggle    Enter  Apply    d  Details    Esc  Cancel"
                };
                lines.push(Line::styled(footer, muted));
            }
            Page::Closed => {}
        }
        frame.render_widget(
            Paragraph::new(lines).style(panel),
            Rect::new(
                area.x + 2,
                area.y + 1,
                width.saturating_sub(4),
                height.saturating_sub(2),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn fixture() -> (Picker, mpsc::Receiver<Command>, mpsc::Sender<Reply>) {
        let (command, requests) = mpsc::channel();
        let (send, replies) = mpsc::channel();
        (
            Picker {
                command,
                replies,
                page: Page::Closed,
                rows: vec![],
                cursor: 0,
                first: 0,
                bounds: Rect::default(),
                message: None,
                saved: false,
                generation: 0,
                select_available: false,
                offer_requested: false,
                diagnostics: false,
            },
            requests,
            send,
        )
    }
    fn key(picker: &mut Picker, code: KeyCode) {
        picker.key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    fn row(id: &str) -> HarnessRow {
        HarnessRow {
            id: id.into(),
            name: id.into(),
            enabled: false,
            upgrade: false,
            available: true,
            status: "Off".into(),
            endpoint: Some("127.0.0.1:14318".into()),
            issue: None,
        }
    }
    #[test]
    fn offer_skip_cancel_and_stale_discovery() {
        let (mut p, requests, send) = fixture();
        send.send(Reply::Offer).unwrap();
        p.poll();
        key(&mut p, KeyCode::Char('s'));
        assert!(matches!(requests.recv().unwrap(), Command::Skip));
        send.send(Reply::Skipped(Ok(()))).unwrap();
        p.poll();
        assert!(!p.active());
        p.open();
        let Command::List(old) = requests.recv().unwrap() else {
            panic!()
        };
        key(&mut p, KeyCode::Esc);
        p.open();
        let Command::List(current) = requests.recv().unwrap() else {
            panic!()
        };
        send.send(Reply::Rows(old, vec![row("obsolete")])).unwrap();
        p.poll();
        assert!(p.rows.is_empty());
        send.send(Reply::Rows(current, vec![])).unwrap();
        p.poll();
        for (w, h) in [(60, 18), (80, 24), (120, 32)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| p.draw(f)).unwrap();
            let rendered = t
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>();
            assert!(rendered.contains("No harnesses detected") && rendered.contains("Enter  Done"));
        }
        key(&mut p, KeyCode::Esc);
        assert!(requests.try_recv().is_err());
    }
    #[test]
    fn enable_offers_supported_harnesses_and_applies_only_the_selected_rows() {
        let (mut picker, requests, replies) = fixture();
        replies.send(Reply::Offer).unwrap();
        picker.poll();
        key(&mut picker, KeyCode::Char('E'));
        let Command::List(id) = requests.recv().unwrap() else {
            panic!()
        };
        let mut unavailable = row("unavailable");
        unavailable.available = false;
        replies
            .send(Reply::Rows(
                id,
                vec![row("first"), row("second"), unavailable],
            ))
            .unwrap();
        picker.poll();
        assert!(requests.try_recv().is_err());
        assert_eq!(
            picker
                .rows
                .iter()
                .map(|(_, selected)| *selected)
                .collect::<Vec<_>>(),
            [true, true, false]
        );
        key(&mut picker, KeyCode::Char(' '));
        key(&mut picker, KeyCode::Enter);
        let Command::Apply(changes) = requests.recv().unwrap() else {
            panic!()
        };
        assert_eq!(changes, [("second".into(), true)]);
    }

    #[test]
    fn apply_retries_only_failed_rows_and_discards_unapplied_changes() {
        let (mut p, requests, send) = fixture();
        p.open();
        let Command::List(id) = requests.recv().unwrap() else {
            panic!()
        };
        send.send(Reply::Rows(id, vec![row("one"), row("two")]))
            .unwrap();
        p.poll();
        key(&mut p, KeyCode::Char(' '));
        key(&mut p, KeyCode::Down);
        key(&mut p, KeyCode::Char(' '));
        key(&mut p, KeyCode::Enter);
        let Command::Apply(changes) = requests.recv().unwrap() else {
            panic!()
        };
        assert_eq!(changes.len(), 2);
        let mut one = row("one");
        one.enabled = true;
        send.send(Reply::Applied(
            vec![
                ("one".into(), Ok(one)),
                ("two".into(), Err("Could not write".into())),
            ],
            Ok(()),
        ))
        .unwrap();
        p.poll();
        assert_eq!(p.rows[1].0.status, "Setup step failed");
        assert_eq!(p.rows[1].0.issue, Some(SetupIssue::Other));
        key(&mut p, KeyCode::Enter);
        let Command::Apply(changes) = requests.recv().unwrap() else {
            panic!()
        };
        assert_eq!(changes, vec![("two".into(), true)]);
        let mut two = row("two");
        two.enabled = true;
        send.send(Reply::Applied(vec![("two".into(), Ok(two))], Ok(())))
            .unwrap();
        p.poll();
        assert!(p.saved);
        key(&mut p, KeyCode::Char(' '));
        key(&mut p, KeyCode::Esc);
        assert!(!p.active() && requests.try_recv().is_err());
    }

    #[derive(Clone)]
    struct FakeState {
        first_launch: bool,
        remembers: usize,
        list_calls: usize,
        applies: Vec<(String, bool)>,
        rows: Vec<HarnessRow>,
        fail_remaining: usize,
    }
    struct FakeSetup(Arc<Mutex<FakeState>>);
    impl Setup for FakeSetup {
        fn first_launch(&self) -> bool {
            self.0.lock().unwrap().first_launch
        }
        fn remember(&self) -> Result<(), String> {
            let mut state = self.0.lock().unwrap();
            state.remembers += 1;
            state.first_launch = false;
            Ok(())
        }
        fn list(&self) -> Vec<HarnessRow> {
            let mut state = self.0.lock().unwrap();
            state.list_calls += 1;
            state.rows.clone()
        }
        fn apply(&self, id: &str, enabled: bool) -> Result<HarnessRow, String> {
            let mut state = self.0.lock().unwrap();
            state.applies.push((id.into(), enabled));
            if id == "bad" && state.fail_remaining > 0 {
                state.fail_remaining -= 1;
                return Err("Could not write".into());
            }
            let Some(row) = state.rows.iter_mut().find(|row| row.id == id) else {
                return Err("Unknown harness".into());
            };
            row.enabled = enabled;
            row.upgrade = false;
            row.status = if enabled {
                "Configured · next session".into()
            } else {
                "Off".into()
            };
            Ok(row.clone())
        }
    }
    fn fake(
        rows: Vec<HarnessRow>,
        first_launch: bool,
        fail_remaining: usize,
    ) -> (FakeSetup, Arc<Mutex<FakeState>>) {
        let state = Arc::new(Mutex::new(FakeState {
            first_launch,
            remembers: 0,
            list_calls: 0,
            applies: vec![],
            rows,
            fail_remaining,
        }));
        (FakeSetup(Arc::clone(&state)), state)
    }
    fn settle(picker: &mut Picker) {
        for _ in 0..15 {
            let _ = picker.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn wait_for(picker: &mut Picker, condition: impl Fn(&Picker) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let _ = picker.poll();
            if condition(picker) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for picker");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn rendered(picker: &mut Picker, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| picker.draw(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn startup_never_offers_tracing_before_useful_content() {
        let (setup, state) = fake(vec![row("one")], true, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            settle(&mut picker);
            assert!(!picker.active(), "startup must not open a tracing modal");
            let log = state.lock().unwrap();
            assert_eq!(log.list_calls, 0);
            assert_eq!(log.remembers, 0);
            assert!(log.applies.is_empty());
            drop(log);

            picker.offer();
            wait_for(&mut picker, |picker| picker.page == Page::Offer);
            assert!(picker.active());
            assert!(rendered(&mut picker, 80, 24).contains("Enable local OpenTelemetry tracing"));
            let log = state.lock().unwrap();
            assert_eq!(log.list_calls, 0, "the offer itself only reads preference");
            assert_eq!(log.remembers, 0);
            assert!(log.applies.is_empty(), "no settings write without consent");
        });
    }

    #[test]
    fn skip_remembers_only_the_preference_without_writing_harness_settings() {
        let (setup, state) = fake(vec![row("one")], true, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.offer();
            wait_for(&mut picker, |picker| picker.page == Page::Offer);
            key(&mut picker, KeyCode::Char('s'));
            wait_for(&mut picker, |picker| !picker.active());
            {
                let state = state.lock().unwrap();
                assert_eq!(state.remembers, 1);
                assert!(!state.first_launch);
                assert!(
                    state.applies.is_empty(),
                    "skip must not write harness settings"
                );
            }
            {
                let mut second = Picker::start(scope, Box::new(FakeSetup(Arc::clone(&state))));
                second.offer();
                settle(&mut second);
                assert!(!second.active(), "remembered preference suppresses offer");
                second.open();
                wait_for(&mut second, |picker| picker.page == Page::List);
                assert_eq!(state.lock().unwrap().list_calls, 1);
            }
            let state = state.lock().unwrap();
            assert_eq!(state.remembers, 1);
            assert!(state.applies.is_empty());
        });
    }

    #[test]
    fn later_closes_without_remembering_and_reoffers_on_the_next_launch() {
        let (setup, state) = fake(vec![row("one")], true, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.offer();
            wait_for(&mut picker, |picker| picker.page == Page::Offer);
            key(&mut picker, KeyCode::Esc);
            assert!(!picker.active());
            {
                let state = state.lock().unwrap();
                assert_eq!(state.remembers, 0, "later is not remembered");
                assert!(state.first_launch);
                assert!(state.applies.is_empty());
            }
            {
                let mut next = Picker::start(scope, Box::new(FakeSetup(Arc::clone(&state))));
                next.offer();
                wait_for(&mut next, |picker| picker.page == Page::Offer);
                assert!(next.active(), "later may offer again on the next launch");
            }
            let state = state.lock().unwrap();
            assert_eq!(state.remembers, 0);
            assert!(state.applies.is_empty());
        });
    }

    #[test]
    fn existing_preferences_suppress_offer_but_keep_the_explicit_picker() {
        let mut configured = row("configured");
        configured.enabled = true;
        configured.status = "Configured · next session".into();
        let (setup, state) = fake(vec![configured], false, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.offer();
            settle(&mut picker);
            assert!(!picker.active());
            {
                let state = state.lock().unwrap();
                assert_eq!(state.list_calls, 0);
                assert_eq!(state.remembers, 0);
                assert!(state.applies.is_empty());
            }
            picker.open();
            wait_for(&mut picker, |picker| picker.page == Page::List);
            assert!(picker.rows[0].0.enabled);
            assert!(picker.rows[0].1);
            let configured = rendered(&mut picker, 80, 24);
            assert!(configured.contains("Configured"), "{configured}");
            assert!(
                configured.contains("Next step · Restart this harness"),
                "{configured}"
            );
            key(&mut picker, KeyCode::Esc);
            assert!(!picker.active());
            let state = state.lock().unwrap();
            assert_eq!(state.remembers, 0);
            assert!(state.applies.is_empty());
        });
    }

    #[test]
    fn diagnostics_render_without_writing_settings() {
        let mut unsupported = row("unsupported");
        unsupported.available = false;
        unsupported.status = "Verified with 9.9".into();
        let mut conflict = row("conflict");
        conflict.status = "Existing telemetry environment".into();
        let (setup, state) = fake(vec![unsupported, conflict], true, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.open();
            wait_for(&mut picker, |picker| picker.page == Page::List);
            let screen = rendered(&mut picker, 80, 24);
            // Raw/technical status is not on the default surface; the state,
            // consequence and safe next step are.
            assert!(screen.contains("Unsupported"), "{screen}");
            assert!(screen.contains("Cannot export local telemetry"), "{screen}");
            assert!(!screen.contains("Verified with 9.9"), "{screen}");
            key(&mut picker, KeyCode::Char('d'));
            let screen = rendered(&mut picker, 80, 24);
            assert!(screen.contains("Requires harness version 9.9"), "{screen}");
            key(&mut picker, KeyCode::Down);
            let screen = rendered(&mut picker, 80, 24);
            assert!(
                screen.contains("Existing telemetry environment set (values hidden)"),
                "{screen}"
            );
            key(&mut picker, KeyCode::Esc);
            let state = state.lock().unwrap();
            assert!(state.applies.is_empty());
            assert_eq!(state.remembers, 0);
        });
    }

    #[test]
    fn no_source_lists_no_harnesses_and_never_writes_harness_settings() {
        let (setup, state) = fake(vec![], true, 0);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.open();
            wait_for(&mut picker, |picker| picker.page == Page::List);
            let screen = rendered(&mut picker, 80, 24);
            assert!(screen.contains("No harnesses detected"), "{screen}");
            assert!(screen.contains("Enter  Done"), "{screen}");
            key(&mut picker, KeyCode::Enter);
            wait_for(&mut picker, |picker| !picker.active());
            let state = state.lock().unwrap();
            assert!(state.applies.is_empty(), "no harness settings were written");
            assert_eq!(
                state.remembers, 1,
                "Done on no-source records preference only"
            );
            assert_eq!(state.rows.len(), 0);
        });
    }

    #[test]
    fn apply_retries_only_failed_rows_after_explicit_consent() {
        let (setup, state) = fake(vec![row("good"), row("bad")], true, 1);
        std::thread::scope(|scope| {
            let mut picker = Picker::start(scope, Box::new(setup));
            picker.offer();
            wait_for(&mut picker, |picker| picker.page == Page::Offer);
            key(&mut picker, KeyCode::Char('E'));
            wait_for(&mut picker, |picker| picker.page == Page::List);
            {
                let state = state.lock().unwrap();
                assert!(
                    state.applies.is_empty(),
                    "opening the list does not write settings"
                );
                assert_eq!(state.remembers, 0);
            }
            key(&mut picker, KeyCode::Enter);
            wait_for(&mut picker, |picker| {
                picker
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("Enter to retry"))
            });
            {
                let state = state.lock().unwrap();
                assert_eq!(state.applies, [("good".into(), true), ("bad".into(), true)]);
                assert_eq!(state.remembers, 0, "partial failure is not remembered");
                assert!(
                    state
                        .rows
                        .iter()
                        .find(|row| row.id == "good")
                        .unwrap()
                        .enabled
                );
                assert!(
                    !state
                        .rows
                        .iter()
                        .find(|row| row.id == "bad")
                        .unwrap()
                        .enabled
                );
            }
            key(&mut picker, KeyCode::Enter);
            wait_for(&mut picker, |picker| picker.saved);
            {
                let state = state.lock().unwrap();
                assert_eq!(
                    state.applies,
                    [
                        ("good".into(), true),
                        ("bad".into(), true),
                        ("bad".into(), true)
                    ]
                );
                assert_eq!(state.remembers, 1);
                assert!(
                    state
                        .rows
                        .iter()
                        .find(|row| row.id == "bad")
                        .unwrap()
                        .enabled
                );
            }
            key(&mut picker, KeyCode::Esc);
            assert!(!picker.active());
            let state = state.lock().unwrap();
            assert_eq!(state.remembers, 1);
            assert_eq!(state.applies.len(), 3);
        });
    }
    #[test]
    fn tracing_setup_states_disabled_disconnected_and_denied_distinctly_and_hides_secrets() {
        let disabled = row("disabled-agent");
        let mut disconnected = row("disconnected-agent");
        disconnected.status = "Agenturm collector unavailable on port 14318".into();
        disconnected.issue = Some(SetupIssue::CollectorDisconnected);
        let mut denied = row("denied-agent");
        denied.status = r#"Cannot read settings: OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer tok-secret-123 {"api_key":"raw-config"}"#.into();
        denied.issue = Some(SetupIssue::PermissionDenied);
        denied.endpoint = Some("http://user:token@example.com:9999".into());
        let (mut picker, _requests, send) = fixture();
        picker.open();
        let Command::List(_) = _requests.recv().unwrap() else {
            panic!()
        };
        send.send(Reply::Rows(
            picker.generation,
            vec![disabled, disconnected, denied],
        ))
        .unwrap();
        picker.poll();
        for (width, height) in [(80, 24), (120, 36), (60, 18)] {
            let screen = rendered(&mut picker, width, height);
            assert!(screen.contains("Disabled"), "{width}×{height}: {screen}");
            assert!(
                screen.contains("Not exporting local traces or metrics")
                    && screen.contains("Next step · Space to select, Enter to apply"),
                "{width}×{height}: {screen}"
            );
            key(&mut picker, KeyCode::Down);
            let screen = rendered(&mut picker, width, height);
            assert!(
                screen.contains("Disconnected"),
                "{width}×{height}: {screen}"
            );
            assert!(
                screen.contains("Collector unreachable; nothing was saved"),
                "{width}×{height}: {screen}"
            );
            assert!(
                screen.contains("Next step · Start collector or fix OTLP port, retry"),
                "{width}×{height}: {screen}"
            );
            assert!(!screen.contains("Diag ·"), "hidden until diagnostics");
            key(&mut picker, KeyCode::Char('d'));
            let screen = rendered(&mut picker, width, height);
            assert!(
                screen.contains("Collector disconnected") && screen.contains("127.0.0.1:14318"),
                "{width}×{height}: {screen}"
            );
            key(&mut picker, KeyCode::Char('d'));
            key(&mut picker, KeyCode::Down);
            let screen = rendered(&mut picker, width, height);
            assert!(screen.contains("Denied"), "{width}×{height}: {screen}");
            assert!(
                screen.contains("Settings unreadable; nothing changed")
                    && screen.contains("Next step · Fix settings permissions, then reopen"),
                "{width}×{height}: {screen}"
            );
            key(&mut picker, KeyCode::Char('d'));
            let screen = rendered(&mut picker, width, height);
            assert!(
                screen.contains("Permission denied for harness settings"),
                "{width}×{height}: {screen}"
            );
            for secret in [
                "tok-secret-123",
                "OTEL_EXPORTER_OTLP_HEADERS",
                "raw-config",
                "example.com",
                "Bearer",
                "api_key",
            ] {
                assert!(
                    !screen.contains(secret),
                    "{secret} leaked at {width}×{height}: {screen}"
                );
            }
            key(&mut picker, KeyCode::Char('d'));
            key(&mut picker, KeyCode::Up);
            key(&mut picker, KeyCode::Up);
            assert_eq!(picker.cursor, 0);
        }
    }

    #[test]
    fn tracing_setup_classifies_failures_and_accepts_only_loopback_endpoints() {
        assert_eq!(
            classify_issue("Agenturm collector unavailable on port 14318"),
            Some(SetupIssue::CollectorDisconnected)
        );
        assert_eq!(
            classify_issue("Cannot read settings · permission denied"),
            Some(SetupIssue::PermissionDenied)
        );
        assert_eq!(
            classify_issue("Verified with 9.9"),
            Some(SetupIssue::UnsupportedVersion)
        );
        assert_eq!(
            classify_issue("Existing telemetry environment"),
            Some(SetupIssue::EnvironmentConflict)
        );
        assert_eq!(classify_issue("Off"), None);
        assert_eq!(classify_issue("Configured · next session"), None);
        assert_eq!(
            safe_endpoint(Some("127.0.0.1:14318")).as_deref(),
            Some("127.0.0.1:14318")
        );
        assert_eq!(
            safe_endpoint(Some("localhost:4317")).as_deref(),
            Some("localhost:4317")
        );
        assert_eq!(safe_endpoint(Some("http://token@host:4317")), None);
        assert_eq!(safe_endpoint(Some("127.0.0.1:0")), None);
    }
}
