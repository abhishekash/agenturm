//! Workspace navigation for permission history and its immutable event reads.

use super::*;

pub(super) struct Browser {
    data: PermissionTimeline,
    selection: ListState,
    scroll: u16,
}

impl Browser {
    pub(super) fn new(data: PermissionTimeline) -> Self {
        let selected = (!data.events.is_empty()).then_some(0);
        Self {
            data,
            selection: ListState::default().with_selected(selected),
            scroll: 0,
        }
    }

    fn current(&self) -> Option<&PermissionEventRef> {
        let position = self.selection.selected()?;
        let index = *self.data.display_order().get(position)?;
        self.data.events.get(index).map(|event| &event.reference)
    }

    fn replace(&mut self, mut data: PermissionTimeline) {
        let prior = self.current().cloned();
        let order = data.display_order();
        let selected = prior.and_then(|prior| {
            order.iter().position(|index| {
                let next = &data.events[*index].reference;
                next.owner == prior.owner
                    && next.event_id == prior.event_id
                    && next.revision == prior.revision
            })
        });
        let fallback = self
            .selection
            .selected()
            .unwrap_or(0)
            .min(data.events.len().saturating_sub(1));
        self.selection
            .select((!data.events.is_empty()).then(|| selected.unwrap_or(fallback)));
        std::mem::swap(&mut self.data, &mut data);
    }
}

impl Workspace {
    fn active_permission_route(&self) -> Option<&PermissionRoute> {
        match &self.history.last()?.selection {
            HistorySelection::PermissionTimeline(route) => Some(route),
            _ => None,
        }
    }

    pub(super) fn refresh_permissions_if_due(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        wake: Option<&RosterWakeSignal>,
    ) -> bool {
        if self.source != WorkspaceSource::Live
            || self.pending.is_some()
            || self.agents.paused
            || self.palette.is_open()
            || self.help.is_open()
        {
            return false;
        }
        let Some(route) = self
            .active_permission_route()
            .filter(|route| route.live)
            .cloned()
        else {
            return false;
        };
        if wake.and_then(RosterWakeSignal::take).is_none() && Instant::now() < self.refresh_after {
            return false;
        }
        let route = Box::new(route);
        self.request(
            sender,
            self.history_request(HistorySelection::PermissionTimeline(route.clone()), None),
            Change::RefreshPermissions(route),
        );
        true
    }

    pub(super) fn finish_permission_refresh(
        &mut self,
        expected: &PermissionRoute,
        result: Result<WorkspaceResponse, String>,
    ) {
        let Some(view) = self.history.last_mut() else {
            return;
        };
        let HistorySelection::PermissionTimeline(route) = &view.selection else {
            return;
        };
        if !route.live || route.as_ref() != expected {
            return;
        }
        let Ok(WorkspaceResponse::History(mut page)) = result else {
            self.message =
                Some("Permission history unavailable · showing the last verified read".into());
            return;
        };
        let Some(next) = page.features.permission_timeline.take() else {
            return;
        };
        let Some(browser) = &mut view.permissions else {
            return;
        };
        let old = &browser.data.proof;
        let new = &next.proof;
        if old.history_identity != new.history_identity
            || old.snapshot_id.incarnation() != new.snapshot_id.incarnation()
            || old.snapshot_id.watermark() > new.snapshot_id.watermark()
        {
            self.message =
                Some("Permission history unavailable · the source history changed".into());
            return;
        }
        browser.replace(*next);
    }

    fn open_permission_history(&mut self, sender: &mpsc::Sender<WorkspaceRequest>) -> bool {
        let request = self
            .request_detail
            .as_ref()
            .filter(|detail| detail.depth == self.history.len())
            .map(|detail| detail.request.clone());
        let (owner, proof) = if let Some(request) = &request {
            (request.owner.clone(), request.proof.clone())
        } else if let Some(view) = self.history.last()
            && let HistorySelection::TurnReview(turn) = &view.selection
        {
            (
                WorkAnchor {
                    source: turn.harness_id.clone(),
                    session: turn.session_id.clone(),
                    worker: turn.worker_id.clone(),
                    turn: Some(turn.turn_id.clone()),
                },
                RequestProof {
                    snapshot_id: turn.snapshot_id,
                    history_identity: view.page.history_identity.clone(),
                },
            )
        } else {
            return false;
        };
        self.open(
            sender,
            HistorySelection::PermissionTimeline(Box::new(PermissionRoute {
                owner,
                request,
                proof,
                live: self.source == WorkspaceSource::Live,
            })),
        );
        true
    }

    pub(super) fn permission_key(
        &mut self,
        sender: &mpsc::Sender<WorkspaceRequest>,
        code: KeyCode,
    ) -> Option<bool> {
        if self.prompt.is_some()
            || self.prompt_nav.is_some()
            || self.investigation.is_some()
            || self.work.is_some()
            || self.view_io.form.is_some()
            || self.view_io.review_form.is_some()
        {
            return None;
        }
        let focus = self.focus();
        if focus.text_entry() || focus.chooser() {
            return None;
        }
        if let Some(view) = self.history.last_mut()
            && matches!(view.selection, HistorySelection::PermissionEvent(_))
        {
            match code {
                KeyCode::Esc => {
                    self.history.pop();
                    self.generation = self.generation.wrapping_add(1);
                    self.message = None;
                    self.refresh_after = Instant::now();
                }
                KeyCode::Char('q') => return Some(true),
                _ => {
                    if let Some(browser) = &mut view.permissions {
                        browser.scroll = match code {
                            KeyCode::Up | KeyCode::Char('k') => browser.scroll.saturating_sub(1),
                            KeyCode::Down | KeyCode::Char('j') => browser.scroll.saturating_add(1),
                            KeyCode::PageUp => browser.scroll.saturating_sub(8),
                            KeyCode::PageDown => browser.scroll.saturating_add(8),
                            KeyCode::Home => 0,
                            _ => browser.scroll,
                        };
                    }
                }
            }
            return Some(false);
        }
        if let Some(view) = self.history.last_mut()
            && (matches!(view.selection, HistorySelection::PermissionTimeline(_))
                || matches!(
                    view.selection,
                    HistorySelection::Session(_, SessionView::Permissions)
                ) && view.permissions.is_some())
        {
            if matches!(
                view.selection,
                HistorySelection::Session(_, SessionView::Permissions)
            ) && matches!(
                code,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right
            ) {
                self.move_inspector_tab(sender, matches!(code, KeyCode::Tab | KeyCode::Right));
                return Some(false);
            }
            match code {
                KeyCode::Esc => {
                    self.cancel_foreground_read();
                    self.history.pop();
                    self.generation = self.generation.wrapping_add(1);
                    self.message = None;
                    self.refresh_after = Instant::now();
                }
                KeyCode::Char('q') => return Some(true),
                _ => {
                    if let Some(browser) = &mut view.permissions {
                        match code {
                            KeyCode::Up | KeyCode::Char('k') => move_selection(
                                &mut browser.selection,
                                browser.data.events.len(),
                                false,
                            ),
                            KeyCode::Down | KeyCode::Char('j') => move_selection(
                                &mut browser.selection,
                                browser.data.events.len(),
                                true,
                            ),
                            KeyCode::Home if !browser.data.events.is_empty() => {
                                browser.selection.select(Some(0))
                            }
                            KeyCode::End if !browser.data.events.is_empty() => browser
                                .selection
                                .select(Some(browser.data.events.len() - 1)),
                            KeyCode::Enter => {
                                if let Some(reference) = browser.current().cloned() {
                                    self.open(
                                        sender,
                                        HistorySelection::PermissionEvent(Box::new(reference)),
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            return Some(false);
        }
        if code == KeyCode::Char('g') && self.open_permission_history(sender) {
            return Some(false);
        }
        None
    }
}

pub(super) fn draw(frame: &mut Frame, workspace: &mut Workspace) -> bool {
    let Some(view) = workspace.history.last_mut() else {
        return false;
    };
    let session_owner;
    let (owner, is_event) = match &view.selection {
        HistorySelection::PermissionTimeline(route) => (&route.owner, false),
        HistorySelection::PermissionEvent(event) => (&event.owner, true),
        HistorySelection::Session(session, SessionView::Permissions)
            if view.permissions.is_some() =>
        {
            session_owner = WorkAnchor::from(session);
            (&session_owner, false)
        }
        _ => return false,
    };
    let full = frame.area();
    if full.width < 60 || full.height < 18 {
        theme::resize_notice(frame, "60×18 or larger");
        return true;
    }
    let session_tab = matches!(
        view.selection,
        HistorySelection::Session(_, SessionView::Permissions)
    );
    let live = matches!(
        &view.selection,
        HistorySelection::PermissionTimeline(route) if route.live
    );
    let [title, context, tabs, coverage, list, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(u16::from(session_tab)),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(full);
    if session_tab {
        inspector::draw_tabs(
            frame,
            tabs,
            inspector::Tab::Permissions,
            Some(&mut workspace.pointer),
        );
    }
    let heading = if is_event {
        "Permission event · pinned"
    } else {
        "Permission history"
    };
    frame.render_widget(
        Paragraph::new(format!(
            " Agenturm / {heading} · {}",
            workspace.source.label()
        ))
        .style(heading_style()),
        title,
    );
    let owner = workspace.agents.catalog_labels.request_context(owner);
    frame.render_widget(
        Paragraph::new(format!(" {}", visible_text(&owner))).style(label_style()),
        context,
    );
    let mut notice = Line::default();
    if let Some(browser) = &mut view.permissions {
        let has_events = !browser.data.events.is_empty();
        let has_decision = browser.data.has_decision();
        notice = if browser.data.partial && !is_event {
            Line::from(" History partial · older events may be missing")
        } else if !is_event && has_events && !has_decision {
            Line::from(" No decision recorded in this view")
        } else if !is_event && has_decision {
            Line::from(" Recorded history · dated decisions do not establish current access")
        } else {
            Line::default()
        };
        if is_event {
            draw_event(frame, list, browser);
        } else if !has_events {
            frame.render_widget(
                Paragraph::new(" No permission requests or decisions in this recorded page."),
                list,
            );
        } else {
            draw_timeline(frame, list, browser, live);
        }
    } else {
        frame.render_widget(Paragraph::new(" Permission history unavailable"), list);
    }
    frame.render_widget(Paragraph::new(notice), coverage);
    if let Some(message) = workspace.message.as_deref() {
        frame.render_widget(Paragraph::new(visible_text(message)), status);
    } else if workspace.pending.is_some() {
        frame.render_widget(Paragraph::new(" Reading permission history…"), status);
    }
    let hint = if is_event {
        " ↑↓/PgUp/PgDn read · Esc permission history"
    } else if view
        .permissions
        .as_ref()
        .is_none_or(|b| b.data.events.is_empty())
    {
        if session_tab {
            " Tab sections · Esc back"
        } else {
            " Esc back"
        }
    } else {
        " ↑↓ select · Enter event · Esc back"
    };
    frame.render_widget(Paragraph::new(hint).style(label_style()), keys);
    true
}

fn draw_timeline(frame: &mut Frame, area: Rect, browser: &mut Browser, live: bool) {
    let order = browser.data.display_order();
    let selected = browser.selection.selected().unwrap_or_default();
    let pending = order
        .iter()
        .copied()
        .filter(|index| browser.data.is_pending(&browser.data.events[*index]))
        .collect::<Vec<_>>();
    let earlier = order
        .iter()
        .copied()
        .filter(|index| !browser.data.is_pending(&browser.data.events[*index]))
        .collect::<Vec<_>>();
    let mut lines: Vec<Line<'static>> = Vec::new();
    if !pending.is_empty() {
        lines.push(Line::styled(
            if live {
                " AWAITING A DECISION"
            } else {
                " REQUESTS RECORDED ON THIS PAGE"
            },
            heading_style(),
        ));
        push_event_rows(&mut lines, &browser.data, &order, &pending, selected);
    }
    if !earlier.is_empty() {
        if !pending.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::styled(" EARLIER RECORDED EVENTS", heading_style()));
        push_event_rows(&mut lines, &browser.data, &order, &earlier, selected);
    }
    let visible_height = usize::from(area.height).max(1);
    let selected_line = lines.iter().position(|line| {
        line.spans
            .first()
            .is_some_and(|span| span.content.starts_with('›'))
    });
    let scroll = selected_line
        .filter(|index| *index >= visible_height)
        .map_or(0, |index| index + 1 - visible_height);
    browser.scroll = scroll.min(u16::MAX as usize) as u16;
    frame.render_widget(Paragraph::new(lines).scroll((browser.scroll, 0)), area);
}

fn push_event_rows(
    lines: &mut Vec<Line<'static>>,
    timeline: &PermissionTimeline,
    order: &[usize],
    indices: &[usize],
    selected: usize,
) {
    for index in indices {
        let position = order
            .iter()
            .position(|candidate| candidate == index)
            .unwrap_or(0);
        let event = &timeline.events[*index];
        let marker = if position == selected { "›" } else { " " };
        let mut label = visible_text(&event.label);
        for field in &event.fields {
            if matches!(
                field.label.as_str(),
                "Capability" | "Target" | "Scope" | "Origin"
            ) && !field.value.trim().is_empty()
            {
                label.push_str(" · ");
                label.push_str(&visible_text(&field.value));
            }
        }
        let prefix = match event.kind {
            PermissionEventKind::Request => "Request",
            PermissionEventKind::Decision => "Decision",
            PermissionEventKind::Closure => "Closure",
            PermissionEventKind::Outcome => "Outcome",
        };
        let text = format!("{marker} {prefix:8}  {}  {label}", age(event.timestamp));
        let line = Line::from(text);
        lines.push(if position == selected {
            line.style(selection_style())
        } else {
            line
        });
    }
}

fn draw_event(frame: &mut Frame, area: Rect, browser: &mut Browser) {
    let Some(event) = browser.data.events.first() else {
        frame.render_widget(Paragraph::new(" Permission event unavailable"), area);
        return;
    };
    let mut rows = vec![event.label.clone()];
    if event.timestamp != 0
        && let Ok(time) =
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(event.timestamp))
    {
        rows.push(format!(
            "Recorded · {} {:02}:{:02}:{:02} UTC",
            time.date(),
            time.hour(),
            time.minute(),
            time.second()
        ));
    }
    rows.extend(
        event
            .fields
            .iter()
            .filter(|row| !row.value.trim().is_empty())
            .map(|row| format!("{} · {}", row.label, row.value)),
    );
    if let Some(link) = &event.linked_request {
        rows.push(format!(
            "Request reference · {} r{}",
            link.event_id, link.revision
        ));
    }
    if let Some(link) = &event.linked_decision {
        rows.push(format!(
            "Decision reference · {} r{}",
            link.event_id, link.revision
        ));
    }
    rows.push(format!(
        "Source reference · snapshot {}",
        event.reference.proof.snapshot_id
    ));
    let width = usize::from(area.width.saturating_sub(2));
    let lines = rows
        .iter()
        .flat_map(|line| {
            theme::wrap_cells(&visible_text(line), width)
                .into_iter()
                .map(|line| Line::from(format!(" {line}")))
        })
        .collect::<Vec<_>>();
    browser.scroll = browser.scroll.min(
        lines
            .len()
            .saturating_sub(usize::from(area.height))
            .min(u16::MAX as usize) as u16,
    );
    frame.render_widget(Paragraph::new(lines).scroll((browser.scroll, 0)), area);
}
