//! Copy/export interactions over a frozen, metadata-only display document.
use super::*;
use crate::loaded_view::{
    ClipboardDelivery, ClipboardPolicy, LoadedView, NativeClipboardJob, NativeClipboardOutcome,
    prepare_clipboard_copy, spawn_native_clipboard_copy,
};
use crate::workbench::{ReviewDocumentRequest, ReviewFormat};

pub(super) struct PendingClipboard {
    pub(super) delivery: ClipboardDelivery,
    pub(super) subject: ClipboardSubject,
}

pub(super) struct ActiveNativeClipboard {
    pub(super) job: NativeClipboardJob,
    pub(super) subject: ClipboardSubject,
}

pub(super) struct ViewIo {
    pub(super) form: Option<ExportForm>,
    pub(super) review_form: Option<ReviewExportForm>,
    pub(super) clipboard: Option<PendingClipboard>,
    pub(super) queued_clipboard: std::collections::VecDeque<PendingClipboard>,
    pub(super) native_copy: Option<ActiveNativeClipboard>,
    pub(super) clipboard_policy: ClipboardPolicy,
    pub(super) clipboard_cancel: Arc<AtomicBool>,
}

impl Default for ViewIo {
    fn default() -> Self {
        Self {
            form: None,
            review_form: None,
            clipboard: None,
            queued_clipboard: std::collections::VecDeque::new(),
            native_copy: None,
            clipboard_policy: ClipboardPolicy::current(),
            clipboard_cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum ClipboardSubject {
    View,
    ResumeCommand,
    ReviewReceipt(String),
    Selection,
}

impl ClipboardSubject {
    fn success(&self) -> String {
        match self {
            Self::View => "View copied".into(),
            Self::ResumeCommand => "Resume command copied".into(),
            Self::ReviewReceipt(scope) => format!("Review receipt copied · {scope}"),
            Self::Selection => "Selection copied".into(),
        }
    }

    fn terminal(&self) -> String {
        match self {
            Self::View | Self::Selection => {
                "Clipboard request sent · terminal permission/support required".into()
            }
            Self::ResumeCommand => "Resume command copied · terminal support required".into(),
            Self::ReviewReceipt(scope) => {
                format!("Review receipt copied · {scope} · terminal permission/support required")
            }
        }
    }

    fn native_pending(&self) -> String {
        match self {
            Self::View | Self::Selection => "Clipboard copy started · macOS clipboard".into(),
            Self::ResumeCommand => "Resume command copy started · macOS clipboard".into(),
            Self::ReviewReceipt(scope) => {
                format!("Review receipt copy started · {scope} · macOS clipboard")
            }
        }
    }

    fn native_success(&self) -> String {
        format!("{} · macOS clipboard", self.success())
    }

    fn native_fallback(&self) -> String {
        format!("Native clipboard unavailable · {}", self.terminal())
    }
}

pub(super) struct ExportForm {
    document: LoadedView,
    directory: String,
    message: Option<String>,
}

/// Destination form for the bounded Review receipt. It stays open on a
/// collision so the operator can choose a new directory without losing the
/// selected review scope.
pub(super) struct ReviewExportForm {
    pub(super) query: crate::workbench::PinnedReviewQuery,
    /// Readable run scope; exact source/session keys stay in receipt metadata.
    pub(super) owner: String,
    pub(super) format: ReviewFormat,
    pub(super) directory: String,
    pub(super) message: Option<String>,
}

impl ReviewExportForm {
    pub(super) fn new(query: crate::workbench::PinnedReviewQuery, owner: String) -> Self {
        Self {
            query,
            owner,
            format: ReviewFormat::Markdown,
            directory: String::new(),
            message: None,
        }
    }

    fn cycle_format(&mut self) {
        self.format = match self.format {
            ReviewFormat::Markdown => ReviewFormat::Html,
            ReviewFormat::Html => ReviewFormat::Json,
            ReviewFormat::Json => ReviewFormat::Text,
            ReviewFormat::Text => ReviewFormat::Markdown,
        };
    }
}

impl Workspace {
    /// Validate the current selection and queue exactly one bounded copy plan.
    /// Selection authority, byte caps and cancellation are settled before any
    /// backend is chosen; a native write only starts from the terminal loop.
    pub(super) fn queue_clipboard_copy(
        &mut self,
        selection: Option<&str>,
        subject: ClipboardSubject,
    ) {
        match prepare_clipboard_copy(
            selection,
            &self.view_io.clipboard_cancel,
            self.view_io.clipboard_policy,
        ) {
            Ok(delivery) => {
                let message = match &delivery {
                    ClipboardDelivery::Native { .. } => subject.native_pending(),
                    ClipboardDelivery::Terminal { .. } => subject.terminal(),
                };
                let pending = PendingClipboard { delivery, subject };
                if self.view_io.clipboard.is_none() {
                    self.view_io.clipboard = Some(pending);
                } else {
                    self.view_io.queued_clipboard.push_back(pending);
                }
                self.message = Some(message);
            }
            Err(error) => self.message = Some(error),
        }
    }

    /// Collect a completed native copy without blocking the cockpit. A native
    /// backend that is unavailable before writing may hand off to one terminal
    /// OSC 52 request; every other failure is reported visibly.
    pub(super) fn poll_clipboard_copy(&mut self) -> bool {
        let Some(active) = self.view_io.native_copy.as_mut() else {
            return false;
        };
        let Some(outcome) = active.job.try_finish() else {
            return false;
        };
        let active = self.view_io.native_copy.take().expect("checked active job");
        match outcome {
            NativeClipboardOutcome::Copied => {
                self.message = Some(active.subject.native_success());
            }
            NativeClipboardOutcome::TerminalFallback(request) => {
                self.message = Some(active.subject.native_fallback());
                let fallback = PendingClipboard {
                    delivery: ClipboardDelivery::Terminal { request },
                    subject: active.subject,
                };
                if let Some(newer) = self.view_io.clipboard.take() {
                    self.view_io.queued_clipboard.push_front(newer);
                }
                self.view_io.clipboard = Some(fallback);
            }
            NativeClipboardOutcome::Failed(reason) => {
                self.message = Some(format!("Clipboard copy failed · {reason}"));
            }
            NativeClipboardOutcome::Cancelled => {
                self.message = Some("Clipboard copy cancelled".into());
            }
        }
        true
    }

    pub(super) fn start_native_clipboard(&mut self, payload: Vec<u8>, subject: ClipboardSubject) {
        self.view_io.native_copy = Some(ActiveNativeClipboard {
            job: spawn_native_clipboard_copy(payload, Arc::clone(&self.view_io.clipboard_cancel)),
            subject,
        });
    }

    /// Review-scoped actions run before the loaded-view copy/export path so the
    /// frozen receipt, not the pane metadata, is the document under `c`/`x`.
    pub(super) fn review_io_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> Option<bool> {
        if self.prompt.is_some() || self.work.is_some() || self.investigation.is_some() {
            return None;
        }
        if self.view_io.form.is_some() {
            return None;
        }
        if let Some(form) = &mut self.view_io.review_form {
            match key.code {
                KeyCode::Esc => {
                    self.view_io.review_form = None;
                    self.generation = self.generation.wrapping_add(1);
                }
                _ if self.pending.is_some() => {
                    form.message = Some(
                        "Export pending · Esc closes this form; a completed write is not undone"
                            .into(),
                    );
                }
                KeyCode::Tab | KeyCode::BackTab => form.cycle_format(),
                KeyCode::Backspace => {
                    form.directory.pop();
                }
                KeyCode::Enter if form.directory.trim().is_empty() => {
                    form.message = Some("Enter a new export directory".into());
                }
                KeyCode::Enter => {
                    let request = ReviewDocumentRequest {
                        query: form.query.clone(),
                        format: form.format,
                        directory: Some(form.directory.clone()),
                    };
                    form.message = Some(
                        "Writing review.md, review.html and review.json; a collision leaves this form open"
                            .into(),
                    );
                    let directory = request.directory.clone().expect("export directory");
                    self.request(
                        sender,
                        WorkspaceRequest::Work(WorkCommand::ReviewReceipt(Box::new(request))),
                        Change::ReviewExport(directory),
                    );
                }
                KeyCode::Char('f') if key.modifiers == KeyModifiers::CONTROL => {
                    form.cycle_format();
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && form.directory.len() + c.len_utf8() <= 4096 =>
                {
                    form.directory.push(c);
                }
                _ => {}
            }
            return Some(false);
        }
        if !self.review_controls_focused() {
            return None;
        }
        let focus = self.focus();
        if focus.text_entry() || focus.chooser() {
            return None;
        }
        let anchor = self.review_anchor()?;
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Char('c') => {
                let Some(query) = self.pinned_review_query() else {
                    self.message = Some(
                        "Review receipt unavailable · loaded history identity is missing".into(),
                    );
                    return Some(false);
                };
                let request = ReviewDocumentRequest {
                    query,
                    format: ReviewFormat::Text,
                    directory: None,
                };
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::ReviewReceipt(Box::new(request))),
                    Change::ReviewCopy,
                );
                Some(false)
            }
            KeyCode::Char('x') => {
                if let Some(query) = self.pinned_review_query() {
                    let owner = self
                        .selected_session()
                        .map(|session| {
                            let mut label = self
                                .agents
                                .catalog_labels
                                .session_name(session)
                                .into_owned();
                            let runtime = session.provider_label();
                            if !label.split(" · ").any(|part| part == runtime) {
                                if !label.is_empty() {
                                    label.push_str(" · ");
                                }
                                label.push_str(runtime);
                            }
                            label
                        })
                        .unwrap_or_else(|| "Selected review scope".into());
                    self.view_io.review_form = Some(ReviewExportForm::new(query, owner));
                    self.privacy.show_export();
                } else {
                    self.message = Some(
                        "Review export unavailable · loaded history identity is missing".into(),
                    );
                    return Some(false);
                }
                self.message = None;
                Some(false)
            }
            KeyCode::Char('s') => {
                let title = format!(
                    "Review · {} / {}",
                    visible_text(&anchor.source),
                    visible_text(&anchor.session)
                );
                let mut note = format!(
                    "Saved from Review for {} / {}.",
                    anchor.source, anchor.session
                );
                if let Some(turn) = &anchor.turn {
                    note.push_str(&format!(" Turn {turn}."));
                }
                if let Some(worker) = &anchor.worker {
                    note.push_str(&format!(" Worker {worker}."));
                }
                note.push_str(" Use Copy or Export for the bounded review receipt.");
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::DraftReviewTask {
                        anchor,
                        title,
                        note,
                    }),
                    Change::Work(None),
                );
                Some(false)
            }
            KeyCode::Char('o') => {
                let Some(query) = self.pinned_review_query() else {
                    self.message = Some(
                        "Review excerpts unavailable · loaded history identity is missing".into(),
                    );
                    return Some(false);
                };
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::ReviewExcerpts(query)),
                    Change::Work(None),
                );
                Some(false)
            }
            KeyCode::Char('d') => {
                let title = format!(
                    "Draft · {} / {}",
                    visible_text(&anchor.source),
                    visible_text(&anchor.session)
                );
                self.request(
                    sender,
                    WorkspaceRequest::Work(WorkCommand::DraftReviewTask {
                        anchor,
                        title,
                        note: String::new(),
                    }),
                    Change::Work(None),
                );
                Some(false)
            }
            KeyCode::Char('g' | 'm') => {
                self.message = Some(
                    "Review workspace mapping is unavailable · no verified workspace binding for this evidence"
                        .into(),
                );
                Some(false)
            }
            _ => None,
        }
    }

    pub(super) fn loaded_view(&self) -> Option<LoadedView> {
        if self.prompt.is_some()
            || self.prompt_receiver.is_some()
            || self
                .prompt_nav
                .as_ref()
                .is_some_and(|nav| nav.reader_open())
            || self.work.is_some()
            || self.view_io.review_form.is_some()
            || self.agents.editing
        {
            return None;
        }
        if let Some(view) = self.history.last() {
            let page = &view.page;
            if page.ui.help
                || page.turn_picker.is_some()
                || page.operation_picker.is_some()
                || page.evaluation_picker.is_some()
            {
                return None;
            }
            if let Some(analytics) = view.active_analytics() {
                return Some(analytics.loaded_view());
            }
            let scope = match &view.selection {
                HistorySelection::ReviewEdits(_)
                | HistorySelection::PermissionTimeline(_)
                | HistorySelection::PermissionEvent(_) => return None,
                HistorySelection::All(_) => "Workspace · loaded metadata page".into(),
                HistorySelection::Session(session, _) => {
                    format!("{} / {}", session.harness_id, session.session_id)
                }
                HistorySelection::McpSearch {
                    scope, snapshot_id, ..
                } => {
                    let owner = scope.anchor().map_or_else(
                        || "All authorized sources".into(),
                        |row| {
                            let mut owner = format!("{} / {}", row.source, row.session);
                            if let Some(turn) = row.turn {
                                owner.push_str(" / turn ");
                                owner.push_str(&turn);
                            }
                            if let Some(worker) = row.worker {
                                owner.push_str(" / worker ");
                                owner.push_str(&worker);
                            }
                            owner
                        },
                    );
                    format!("{owner} / retained MCP search / snapshot {snapshot_id}")
                }
                HistorySelection::McpTraces {
                    source_id,
                    event_id,
                    revision,
                    snapshot_id,
                } => format!(
                    "{} / MCP call {} r{} / snapshot {}",
                    source_id.as_str(),
                    event_id,
                    revision,
                    snapshot_id
                ),
                HistorySelection::Turn(turn) => format!(
                    "{} / {} / turn {}",
                    turn.harness_id, turn.session_id, turn.turn_id
                ),
                HistorySelection::TurnReview(turn) => format!(
                    "{} / {} / turn {}",
                    turn.harness_id, turn.session_id, turn.turn_id
                ),
            };
            if let Some(table) = page.operation_table.active_ref(&page.ui)
                && let Some(row) = table.selected_row()
                && !row.evidence.is_empty()
            {
                let mut selected_scope = scope.clone();
                selected_scope.push_str(&format!(
                    " · selected operation {} · {} · loaded page only",
                    visible_text(&row.tool),
                    visible_text(row.server.as_deref().unwrap_or("server unreported"))
                ));
                return Some(LoadedView {
                    title: format!(
                        "{} · selected operation",
                        page.ui.selected_title().unwrap_or("Operations")
                    ),
                    scope: selected_scope,
                    rows: row.evidence.clone(),
                    truncated: false,
                });
            }
            let references = page.ui.selected_evidence_references();
            if let Some((title, row, position, total)) = page.ui.selected_evidence_export() {
                return Some(LoadedView::selected_evidence(
                    format!("{title} · selected evidence"),
                    scope,
                    row,
                    &references,
                    position,
                    total,
                ));
            }
            let pane = page.ui.panes.get(page.ui.selected)?;
            Some(LoadedView {
                title: pane.title.clone(),
                scope,
                rows: pane.rows.clone(),
                truncated: page.ui.truncated,
            })
        } else {
            if self.agents.help {
                return None;
            }
            let catalog = self.agents.catalog.as_ref()?;
            Some(LoadedView {
                title: "Agenturm command center".into(),
                scope: "Loaded and filtered session page".into(),
                rows: self
                    .agents
                    .visible
                    .iter()
                    .filter_map(|item| catalog.sessions.get(item.index))
                    .map(|row| MetricRow {
                        label: format!("{} / {}", row.harness_id, row.session_id),
                        value: format!(
                            "task={} · project={} · project_origin={} · state={} · updated_unix_ns={}",
                            command_center::name(row),
                            command_center::project(row),
                            match row.project_origin { Some(ProjectOrigin::OperatorTaskWorkspace) => "operator_task_workspace", Some(ProjectOrigin::NativeRecordedWorkspace) => "native_recorded_workspace", None => "unavailable" },
                            recorded_state(row),
                            row.updated_at_unix_ns
                        ),
                    })
                    .collect(),
                truncated: catalog.older.is_some(),
            })
        }
    }

    /// Returns None when another focus owner should handle the key.
    pub(super) fn view_io_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        key: event::KeyEvent,
    ) -> Option<bool> {
        if self.prompt.is_some()
            || self.prompt_receiver.is_some()
            || self
                .prompt_nav
                .as_ref()
                .is_some_and(|nav| nav.reader_open())
            || self.work.is_some()
        {
            return None;
        }
        if let Some(form) = &mut self.view_io.form {
            match key.code {
                KeyCode::Esc => {
                    self.view_io.form = None;
                    self.generation = self.generation.wrapping_add(1);
                }
                KeyCode::Backspace => {
                    form.directory.pop();
                    form.message = None;
                }
                KeyCode::Enter if self.pending.is_some() => {
                    form.message = Some("Wait for the current read before exporting".into());
                }
                KeyCode::Enter => {
                    if let Err(reason) =
                        crate::workbench::validate_export_directory(&form.directory)
                    {
                        form.message = Some(reason.into());
                    } else {
                        form.message = None;
                        let directory = form.directory.trim().to_owned();
                        let document = form.document.clone();
                        self.request(
                            sender,
                            WorkspaceRequest::Work(WorkCommand::ExportView {
                                document,
                                directory,
                            }),
                            Change::Work(None),
                        );
                    }
                }
                KeyCode::Char(c)
                    if !c.is_control()
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && form.directory.len() + c.len_utf8() <= 4096 =>
                {
                    form.directory.push(c);
                    form.message = None;
                }
                _ => {}
            }
            return Some(false);
        }
        let focus = self.focus();
        if focus.text_entry() || focus.chooser() {
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            || !matches!(key.code, KeyCode::Char('c' | 'x'))
        {
            return None;
        }
        // In a selected session inspector, lowercase `c` opens the Changes
        // section; Ctrl+C (handled above) and other views keep copy.
        if key.code == KeyCode::Char('c')
            && self.history.last().is_some_and(|view| {
                matches!(&view.selection, HistorySelection::Session(_, session_view)
                    if inspector::Tab::from_view(*session_view).is_some())
            })
        {
            return None;
        }
        let document = self.loaded_view()?;
        let text = match document.plain_text() {
            Ok(text) => text,
            Err(error) => {
                self.message = Some(error);
                return Some(false);
            }
        };
        match key.code {
            KeyCode::Char('c') => {
                self.queue_clipboard_copy(Some(&text), ClipboardSubject::View);
            }
            KeyCode::Char('x') => {
                self.view_io.form = Some(ExportForm {
                    document,
                    directory: String::new(),
                    message: None,
                });
                self.privacy.show_export();
                self.message = None;
            }
            _ => unreachable!(),
        }
        Some(false)
    }
}

pub(super) fn draw_review_export(
    frame: &mut Frame,
    form: &ReviewExportForm,
    message: Option<&str>,
) {
    let [body, footer] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(frame.area());
    let coverage = format!(
        "{} · {}",
        if form.query.all_workers {
            "All recorded workers".to_owned()
        } else if form.query.anchor.worker.is_some() {
            "One recorded worker".to_owned()
        } else {
            "Main agent only".to_owned()
        },
        if form.query.anchor.turn.is_some() {
            "Exact recorded turn".to_owned()
        } else {
            "Whole recorded session".to_owned()
        }
    );
    let lines = vec![
        Line::styled("Export review receipt", heading_style()),
        Line::from(format!("Scope  {}", visible_text(&form.owner))),
        Line::from(format!("Coverage  {coverage}")),
        Line::from(format!(
            "Format {} · Tab / Ctrl+F cycle",
            form.format.as_str()
        )),
        Line::from(""),
        crate::components::field(
            "New directory:",
            &form.directory,
            "destination path",
            true,
            body.width.saturating_sub(2),
        ),
        Line::from(""),
        Line::from("Saves review.md, review.html and review.json."),
        Line::from(
            "Omissions  Private prompts, transcripts and unselected excerpts are excluded unless explicitly retained.",
        ),
        Line::from("Bounded to this exact history scope · partial pages stay labelled."),
        Line::from("Exact history references are kept in the receipt metadata."),
        Line::from(
            form.message
                .as_deref()
                .or(message)
                .map(visible_text)
                .unwrap_or_default(),
        ),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(" Export review "))
            .wrap(Wrap { trim: false }),
        body,
    );
    frame.render_widget(
        Paragraph::new("Type a new directory · Tab format · Enter save · Esc cancel"),
        footer,
    );
}

pub(super) fn draw(frame: &mut Frame, form: &ExportForm, message: Option<&str>) {
    let [body, footer] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(frame.area());
    let loaded = format!(
        "{} loaded row(s){}",
        form.document.rows.len(),
        if form.document.truncated {
            " · truncated page"
        } else {
            ""
        }
    );
    let lines = vec![
        Line::styled("Export loaded view", heading_style()),
        Line::from(visible_text(&form.document.title)),
        Line::from(visible_text(&form.document.scope)),
        Line::from(format!("Loaded: {loaded}")),
        Line::from(""),
        crate::components::field(
            "New directory:",
            &form.directory,
            "destination path",
            true,
            body.width.saturating_sub(2),
        ),
        Line::from(""),
        Line::from("Format: view.md, view.html and view.json in a new directory."),
        Line::from(
            "Includes loaded rows and scope only; private prompts, message bodies and transcripts are omitted.",
        ),
        Line::from("Existing destination is refused · files are created private."),
        Line::from(
            form.message
                .as_deref()
                .or(message)
                .map(visible_text)
                .unwrap_or_default(),
        ),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(panel(" Export "))
            .wrap(Wrap { trim: false }),
        body,
    );
    frame.render_widget(
        Paragraph::new("Type a new directory · Enter save · Esc cancel").block(panel("")),
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn export_form_owns_printable_keys_and_cancel_keeps_selection() {
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(SessionCatalog {
            sessions: Vec::new(),
            older: None,
            request_continuation: None,
            local_history_file: None,
            notice: None,
            local_day: 0..u64::MAX,
        });
        let (sender, receiver) = mpsc::channel();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('x'))),
            Some(false)
        );
        workspace.view_io_key(&sender, key(KeyCode::Char('q')));
        assert_eq!(workspace.view_io.form.as_ref().unwrap().directory, "q");
        workspace.view_io_key(&sender, key(KeyCode::Esc));
        assert!(workspace.view_io.form.is_none());
        assert!(receiver.try_recv().is_err());
        workspace.agents.editing = true;
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('c'))),
            None
        );
        assert!(workspace.view_io.clipboard.is_none());
    }

    fn clipboard_workspace() -> Workspace {
        let mut workspace = Workspace::new();
        workspace.agents.catalog = Some(SessionCatalog {
            sessions: Vec::new(),
            older: None,
            request_continuation: None,
            local_history_file: None,
            notice: None,
            local_day: 0..u64::MAX,
        });
        workspace
    }

    #[test]
    fn clipboard_copy_queues_validated_plan_and_refuses_cancelled_or_revoked_selection() {
        let mut workspace = clipboard_workspace();
        let (sender, receiver) = mpsc::channel();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        workspace.view_io.clipboard_policy = ClipboardPolicy {
            macos: true,
            remote_terminal: false,
        };
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('c'))),
            Some(false)
        );
        let expected = workspace.loaded_view().unwrap().plain_text().unwrap();
        let pending = workspace.view_io.clipboard.take().unwrap();
        assert_eq!(
            pending.delivery,
            ClipboardDelivery::Native {
                payload: expected.as_bytes().to_vec()
            }
        );
        assert!(workspace.view_io.native_copy.is_none());
        assert!(receiver.try_recv().is_err());

        workspace
            .view_io
            .clipboard_cancel
            .store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('c'))),
            Some(false)
        );
        assert!(workspace.view_io.clipboard.is_none());
        assert_eq!(
            workspace.message.as_deref(),
            Some("Clipboard copy cancelled")
        );
        workspace
            .view_io
            .clipboard_cancel
            .store(false, std::sync::atomic::Ordering::Release);

        workspace.agents.editing = true;
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('c'))),
            None
        );
        assert!(workspace.view_io.clipboard.is_none());
        workspace.agents.editing = false;

        workspace.view_io.clipboard_policy = ClipboardPolicy {
            macos: true,
            remote_terminal: true,
        };
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('c'))),
            Some(false)
        );
        let pending = workspace.view_io.clipboard.take().unwrap();
        assert_eq!(
            pending.delivery,
            ClipboardDelivery::Terminal {
                request: crate::loaded_view::clipboard_request(&expected).unwrap()
            }
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn clipboard_poll_reports_failure_and_falls_back_once_without_a_real_backend() {
        let mut workspace = Workspace::new();
        workspace.view_io.native_copy = Some(ActiveNativeClipboard {
            job: crate::loaded_view::test_native_clipboard_job(NativeClipboardOutcome::Failed(
                "Native clipboard denied the write".into(),
            )),
            subject: ClipboardSubject::ReviewReceipt("scope".into()),
        });
        assert!(workspace.poll_clipboard_copy());
        assert!(workspace.view_io.native_copy.is_none());
        assert_eq!(
            workspace.message.as_deref(),
            Some("Clipboard copy failed · Native clipboard denied the write")
        );
        assert!(workspace.view_io.clipboard.is_none());

        let request = crate::loaded_view::clipboard_request("fallback").unwrap();
        workspace.view_io.native_copy = Some(ActiveNativeClipboard {
            job: crate::loaded_view::test_native_clipboard_job(
                NativeClipboardOutcome::TerminalFallback(request.clone()),
            ),
            subject: ClipboardSubject::View,
        });
        assert!(workspace.poll_clipboard_copy());
        assert!(workspace.view_io.native_copy.is_none());
        assert!(
            workspace
                .message
                .as_deref()
                .unwrap()
                .starts_with("Native clipboard unavailable · ")
        );
        let pending = workspace.view_io.clipboard.take().unwrap();
        assert_eq!(pending.delivery, ClipboardDelivery::Terminal { request });
        assert_eq!(workspace.view_io.queued_clipboard.len(), 0);
    }

    #[test]
    fn forms_export_form_previews_omissions_and_preserves_input_on_invalid_or_existing_path() {
        let mut workspace = clipboard_workspace();
        let (sender, receiver) = mpsc::channel();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Char('x'))),
            Some(false)
        );
        let form = workspace.view_io.form.as_ref().unwrap();
        assert_eq!(form.directory, "");
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, form, None)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("view.md, view.html and view.json"),
            "{screen}"
        );
        assert!(screen.contains("private prompts"), "{screen}");
        assert!(
            screen.contains("Existing destination is refused"),
            "{screen}"
        );

        // Empty destination: no request, form stays for input.
        workspace.view_io_key(&sender, key(KeyCode::Enter));
        assert!(receiver.try_recv().is_err());
        let form = workspace.view_io.form.as_ref().unwrap();
        assert_eq!(form.directory, "");
        assert!(
            form.message
                .as_deref()
                .unwrap_or_default()
                .contains("Enter a new")
        );

        // Non-existent parent: rejected locally with the typed path preserved.
        for ch in "/ux31-no-such-parent-987654/destination".chars() {
            workspace.view_io_key(&sender, key(KeyCode::Char(ch)));
        }
        workspace.view_io_key(&sender, key(KeyCode::Enter));
        assert!(receiver.try_recv().is_err());
        let form = workspace.view_io.form.as_ref().unwrap();
        assert_eq!(form.directory, "/ux31-no-such-parent-987654/destination");
        assert!(
            form.message
                .as_deref()
                .unwrap_or_default()
                .contains("Parent")
        );

        // Existing destination: overwrite is refused before any write request.
        let existing = std::env::temp_dir();
        workspace.view_io.form.as_mut().unwrap().directory =
            existing.to_string_lossy().into_owned();
        workspace.view_io_key(&sender, key(KeyCode::Enter));
        assert!(receiver.try_recv().is_err());
        let form = workspace.view_io.form.as_ref().unwrap();
        assert_eq!(form.directory, existing.to_string_lossy());
        assert!(
            form.message
                .as_deref()
                .unwrap_or_default()
                .contains("already exists")
        );

        // Invalid trailing separator is rejected and stays editable.
        workspace.view_io.form.as_mut().unwrap().directory = "/".into();
        workspace.view_io_key(&sender, key(KeyCode::Enter));
        assert!(receiver.try_recv().is_err());
        assert_eq!(workspace.view_io.form.as_ref().unwrap().directory, "/");

        // A valid new destination submits one explicit command and keeps the
        // typed directory visible until the user cancels or leaves.
        let destination = std::env::temp_dir().join(format!(
            "agenturm-ux31-view-export-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let destination_text = destination.to_string_lossy().into_owned();
        workspace.view_io.form.as_mut().unwrap().directory = destination_text.clone();
        assert_eq!(
            workspace.view_io_key(&sender, key(KeyCode::Enter)),
            Some(false)
        );
        let Ok(WorkspaceRequest::Work(crate::workbench::WorkCommand::ExportView {
            directory, ..
        })) = receiver.try_recv()
        else {
            panic!("expected exact export request");
        };
        assert_eq!(directory, destination_text);
        assert_eq!(
            workspace.view_io.form.as_ref().unwrap().directory,
            destination_text
        );
        assert!(!destination.exists(), "UI submit alone never writes files");

        // Cancel closes without a second write.
        workspace.view_io_key(&sender, key(KeyCode::Esc));
        assert!(workspace.view_io.form.is_none());
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn forms_review_export_shows_human_scope_coverage_and_omissions_without_raw_ids() {
        let query = crate::workbench::PinnedReviewQuery {
            anchor: crate::workbench::WorkAnchor {
                source: "harness.pi.secret-source".into(),
                session: "secret-session-uuid".into(),
                worker: Some("secret-worker-id".into()),
                turn: Some("secret-turn-id".into()),
            },
            snapshot_id: 7.into(),
            history_identity: "secret-history".into(),
            version: None,
            before: None,
            include_reviews: false,
            all_workers: false,
            events: Vec::new(),
        };
        let form = ReviewExportForm {
            query,
            owner: "Checkout review · Pi".into(),
            format: ReviewFormat::Markdown,
            directory: String::new(),
            message: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 28)).unwrap();
        terminal
            .draw(|frame| draw_review_export(frame, &form, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Scope  Checkout review · Pi"), "{screen}");
        assert!(
            screen.contains("Coverage  One recorded worker · Exact recorded turn"),
            "{screen}"
        );
        assert!(
            screen.contains("Saves review.md, review.html and review.json."),
            "{screen}"
        );
        assert!(
            screen.contains(
                "Omissions  Private prompts, transcripts and unselected excerpts are excluded"
            ),
            "{screen}"
        );
        assert!(
            screen.contains("Exact history references are kept in the receipt metadata."),
            "{screen}"
        );
        for raw in [
            "secret-source",
            "secret-session-uuid",
            "secret-worker-id",
            "secret-turn-id",
            "secret-history",
            "Snapshot 7",
        ] {
            assert!(
                !screen.contains(raw),
                "raw reference '{raw}' shown on default form: {screen}"
            );
        }
    }
}
