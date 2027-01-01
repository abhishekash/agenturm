use super::tests::{
    catalog, mouse_at, press, prompt_page, session, session_history_page, workspace_text,
};
use super::*;
use std::io::Write;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

#[test]
fn recorded_failures_cancel_closed_owner_and_reject_a_late_page() {
    let (entered, started) = mpsc::channel();
    std::thread::scope(|scope| {
        let failure_page = |read: &InvestigationRead, label| {
            let owner = read.owner.as_ref().unwrap();
            let snapshot_id = read.snapshot_id.unwrap();
            WorkspaceResponse::Work(WorkResult::Investigation(Box::new(InvestigationPage {
                rows: vec![InvestigationMatch {
                    position: ObservationPosition {
                        observed_at_unix_ns: 10,
                        harness_id: owner.source.clone(),
                        event_id: "fixture-failure".into(),
                        revision: 1,
                        snapshot_id,
                    },
                    session: Some(owner.session.clone()),
                    turn: None,
                    worker: None,
                    operation: None,
                    label,
                    action: None,
                    source_reference: None,
                }],
                history_identity: read.history_identity.clone(),
                snapshot_id,
                inspected: 1,
                verified: None,
                unavailable: 0,
                next_cursor: None,
                failure_mode: None,
                failure_incidents: Vec::new(),
            })))
        };
        let mut workspace = with_readers(
            scope,
            move |request, cancel| {
                let WorkspaceRequest::Work(WorkCommand::Investigate(read)) = request else {
                    panic!("expected metadata search");
                };
                let owner = read.owner.as_ref().unwrap();
                assert_eq!(read.kind, InvestigationKind::Failures);
                assert_eq!(owner.session, "same-session");
                assert!(owner.worker.is_none() && owner.turn.is_none());
                assert!(read.query.is_empty() && read.cursor.is_none());
                match owner.source.as_str() {
                    "harness.pi.first" => {
                        assert_eq!(read.snapshot_id, Some(11.into()));
                        assert_eq!(read.history_identity.as_deref(), Some("old-history"));
                        let completion = reader::Completion {
                            finished: true,
                            cancelled: Arc::clone(&cancel),
                            result: Ok(failure_page(&read, "STALE FAILURE")),
                        };
                        entered.send(completion).unwrap();
                        let deadline = Instant::now() + TEST_TIMEOUT;
                        while !cancel.load(Ordering::Acquire) {
                            assert!(Instant::now() < deadline, "closing A must cancel its read");
                            std::thread::park_timeout(Duration::from_millis(1));
                        }
                        Err("Cancelled failure read".into())
                    }
                    "harness.pi.second" => {
                        assert_eq!(read.snapshot_id, Some(22.into()));
                        assert_eq!(read.history_identity.as_deref(), Some("new-history"));
                        Ok(failure_page(&read, "CURRENT FAILURE"))
                    }
                    _ => panic!("search escaped the selected source"),
                }
            },
            |_, _| panic!("no roster refresh"),
        );
        let mut first = session("harness.pi.first", "same-session", "completed", None);
        first.task_title = Some("Same task title".into());
        first.turn_id = Some("last-lifecycle-turn".into());
        first.updated_at_unix_ns += 1;
        first.snapshot_id = 11.into();
        first.history_identity = Some("old-history".into());
        let mut second = first.clone();
        second.harness_id = "harness.pi.second".into();
        second.updated_at_unix_ns -= 1;
        second.snapshot_id = 22.into();
        second.history_identity = Some("new-history".into());
        workspace
            .agents
            .update(catalog(vec![first.clone(), second.clone()]));
        workspace.agents.search = "task title".into();
        workspace.agents.apply_filters(Some(&session_key(&first)));
        workspace.agents.display_offset = 1;
        workspace.agents.wheel_scrolling = true;
        let (sender, commands) = mpsc::channel();

        press(
            &mut workspace,
            &sender,
            KeyCode::Char(keymap::RECORDED_FAILURES_KEY),
        );
        let late = started.recv_timeout(TEST_TIMEOUT).unwrap();
        press(&mut workspace, &sender, KeyCode::Esc);
        assert!(late.cancelled.load(Ordering::Acquire));
        assert!(workspace.pending.is_none() && workspace.investigation.is_none());
        assert_eq!(workspace.agents.current(), Some(&first));
        assert_eq!(workspace.agents.search, "task title");
        assert_eq!(workspace.agents.display_offset, 1);
        assert!(workspace.agents.wheel_scrolling);

        press(&mut workspace, &sender, KeyCode::Down);
        assert_eq!(workspace.agents.current(), Some(&second));
        workspace.run_action(&sender, keymap::id::RECORDED_FAILURES);
        assert!(!workspace.accept_read(late));
        assert!(workspace.pending.is_some());
        let loading = workspace_text(&mut workspace, 60, 18);
        assert!(
            loading.contains("Same task title") && loading.contains("Selected session"),
            "{loading}"
        );
        assert!(!loading.contains("harness.pi.second"));
        assert!(!loading.contains("STALE FAILURE"));
        finish_read(&mut workspace, &sender);
        let results = workspace_text(&mut workspace, 60, 18);
        assert!(results.contains("CURRENT FAILURE"));
        assert!(!results.contains("STALE FAILURE"));
        assert!(
            commands.try_recv().is_err(),
            "metadata went down the command lane"
        );
    });
}

#[test]
fn section_navigation_cancels_pending_prompt_text_and_rejects_late_delivery() {
    for pointer in [false, true] {
        let (entered, started) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let (sent, delivered) = mpsc::channel();
        std::thread::scope(|scope| {
            let mut workspace = with_readers(
                scope,
                move |request, cancel| match request {
                    WorkspaceRequest::Work(WorkCommand::Prompts(owner)) => Ok(
                        WorkspaceResponse::Work(WorkResult::PromptHistory(prompt_page(owner))),
                    ),
                    WorkspaceRequest::Work(WorkCommand::RevealPrompt(_, mut delivery)) => {
                        entered.send(cancel).unwrap();
                        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                        let result = reveal(&mut delivery, "LATE PROMPT MUST NOT DISPLAY");
                        sent.send(result.is_ok()).unwrap();
                        result
                    }
                    WorkspaceRequest::History { .. } => {
                        Ok(WorkspaceResponse::History(session_history_page(&[
                            "Changes",
                        ])))
                    }
                    _ => panic!("unexpected read"),
                },
                |_, _| panic!("no scheduled refresh"),
            );
            let row = workspace.agents.current().unwrap().clone();
            workspace.history.push(HistoryView::new(
                HistorySelection::Session(row.clone(), SessionView::Overview),
                session_history_page(&["Session overview"]),
            ));
            let (sender, _) = mpsc::channel();
            workspace.show_prompts(&sender, WorkAnchor::from(&row), false);
            finish_read(&mut workspace, &sender);
            press(&mut workspace, &sender, KeyCode::Enter);
            let cancelled = started.recv_timeout(Duration::from_secs(5)).unwrap();
            let screen = workspace_text(&mut workspace, 80, 24);
            assert!(screen.contains("Loading prompt"));
            if pointer {
                assert!(mouse_at(
                    &mut workspace,
                    &sender,
                    &screen,
                    "Changes",
                    event::MouseEventKind::Down(event::MouseButton::Left),
                ));
            } else {
                press(&mut workspace, &sender, KeyCode::Tab);
            }
            assert!(workspace.prompt_nav.is_none());
            assert!(cancelled.load(Ordering::Acquire));
            release.send(()).unwrap();
            assert!(!delivered.recv_timeout(Duration::from_secs(5)).unwrap());
            finish_read(&mut workspace, &sender);
            let screen = workspace_text(&mut workspace, 80, 24);
            assert!(screen.contains("Changes value"));
            assert!(!screen.contains("LATE PROMPT"));
        });
    }
}

fn with_readers<'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    read: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String>
    + Send
    + 'scope,
    refresh: impl FnMut(WorkspaceRequest, Arc<AtomicBool>) -> Result<WorkspaceResponse, String>
    + Send
    + 'scope,
) -> Workspace {
    let mut workspace = Workspace::new();
    workspace.readers = Some(WorkspaceReaders {
        foreground: reader::Reader::spawn(scope, read),
        refresh: reader::Reader::spawn(scope, refresh),
    });
    let mut selected = session("harness.pi", "selected", "running", None);
    selected.updated_at_unix_ns += 1;
    workspace.agents.update(catalog(vec![
        selected,
        session("harness.pi", "other", "running", None),
    ]));
    workspace
}

fn finish_read(workspace: &mut Workspace, sender: &mpsc::Sender<WorkspaceRequest>) {
    let result = workspace
        .readers
        .as_ref()
        .unwrap()
        .foreground
        .wait_for_completion();
    assert!(workspace.accept_read(result));
    workspace.start_deferred_prompt_read(sender);
}

fn reveal(
    delivery: &mut crate::workbench::PromptDelivery,
    text: &str,
) -> Result<WorkspaceResponse, String> {
    serde_json::to_writer(&mut *delivery, text).map_err(|error| error.to_string())?;
    delivery.flush().map_err(|error| error.to_string())?;
    Ok(WorkspaceResponse::Work(WorkResult::Status(String::new())))
}

#[test]
fn direct_prompt_text_and_back_do_not_wait_for_a_stalled_roster_refresh() {
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut workspace = with_readers(
            scope,
            |request, _| match request {
                WorkspaceRequest::Work(WorkCommand::Prompts(owner)) => {
                    assert_eq!(owner.session, "selected");
                    Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
                        prompt_page(owner),
                    )))
                }
                WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, mut delivery)) => {
                    assert_eq!(entry.event_id, "prompt-event");
                    assert!(entry.snapshot_id.is_some());
                    reveal(&mut delivery, "LATEST FIXTURE PROMPT")
                }
                _ => panic!("unexpected foreground read"),
            },
            move |request, cancel| {
                assert!(matches!(request, WorkspaceRequest::Sessions(None)));
                entered.send(cancel).unwrap();
                blocked.recv_timeout(TEST_TIMEOUT).unwrap();
                Ok(WorkspaceResponse::Sessions(catalog(vec![session(
                    "harness.pi",
                    "late",
                    "running",
                    None,
                )])))
            },
        );
        let (command, commands) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('R'));
        let cancel = started.recv_timeout(TEST_TIMEOUT).unwrap();
        assert!(workspace.pending.is_none());
        press(&mut workspace, &command, KeyCode::Char('P'));
        assert!(cancel.load(Ordering::Acquire));
        assert_eq!(workspace.focus(), keymap::Focus::PromptReader);
        finish_read(&mut workspace, &command);
        finish_read(&mut workspace, &command);
        for width in [60, 80, 120] {
            let text = workspace_text(&mut workspace, width, 24);
            assert!(text.contains("LATEST FIXTURE PROMPT"), "{text}");
            assert!(!text.contains("Loading prompt"), "{text}");
        }
        assert!(!workspace.prompt_nav.as_ref().unwrap().chooser_open());
        assert!(
            !workspace
                .prompt_nav
                .as_ref()
                .unwrap()
                .reader_ref()
                .unwrap()
                .expired(Instant::now() + Duration::from_secs(60))
        );
        assert!(workspace.private_display_gate().is_none());
        assert!(
            commands.try_recv().is_err(),
            "no grant, approval or confirmation request"
        );
        press(&mut workspace, &command, KeyCode::Esc);
        assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);
        assert_eq!(workspace.agents.current().unwrap().session_id, "selected");
        assert!(!workspace_text(&mut workspace, 80, 24).contains("LATEST FIXTURE PROMPT"));
        // Simulate completion winning the send/cancel race: the UI fences
        // queued results too, rather than relying on cooperative cancellation.
        assert!(!workspace.accept_refresh(reader::Completion {
            finished: true,
            cancelled: cancel,
            result: Ok(WorkspaceResponse::Sessions(catalog(vec![session(
                "harness.pi",
                "late",
                "running",
                None
            )]))),
        }));
        assert_eq!(workspace.agents.current().unwrap().session_id, "selected");
        release.send(()).unwrap();
    });
}

#[test]
fn staged_roster_accepts_navigation_and_enriches_the_same_snapshot_in_place() {
    let (release, blocked) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut workspace = with_readers(
            scope,
            |request, _| match request {
                WorkspaceRequest::Work(WorkCommand::Prompts(owner)) => {
                    assert_eq!(owner.session, "selected");
                    Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(
                        prompt_page(owner),
                    )))
                }
                WorkspaceRequest::Work(WorkCommand::RevealPrompt(_, mut delivery)) => {
                    reveal(&mut delivery, "PROMPT BEFORE ENRICHMENT")
                }
                WorkspaceRequest::History {
                    selection: HistorySelection::Session(row, _),
                    ..
                } => {
                    assert_eq!(row.session_id, "selected");
                    Ok(WorkspaceResponse::History(session_history_page(&[
                        "Session overview",
                    ])))
                }
                _ => panic!("unexpected foreground request"),
            },
            |_, _| panic!("replaced by progressive fixture"),
        );
        workspace.agents = AgentList::default();
        workspace.readers.as_mut().unwrap().refresh =
            reader::Reader::spawn_progressive(scope, move |_, cancelled, publish| {
                let mut selected = session("harness.pi", "selected", "running", None);
                selected.updated_at_unix_ns += 10;
                selected.pending_status_known = false;
                selected.review_status_known = false;
                let mut page = catalog(vec![
                    selected,
                    session("harness.pi", "other", "running", None),
                ]);
                assert!(publish(WorkspaceResponse::Sessions(page.clone())));
                blocked.recv_timeout(TEST_TIMEOUT).unwrap();
                assert!(!cancelled.load(Ordering::Acquire));
                page.sessions[0].task_title = Some("Enriched selected title".into());
                page.sessions[0].review_status_known = true;
                page.sessions[0].pending_status_known = true;
                Ok(WorkspaceResponse::Sessions(page))
            });
        let (command, _) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('R'));
        let take_refresh = |workspace: &mut Workspace| {
            let refresh = workspace
                .readers
                .as_ref()
                .unwrap()
                .refresh
                .wait_for_completion();
            assert!(workspace.accept_refresh(refresh));
        };
        take_refresh(&mut workspace);
        assert!(!workspace.agents.current().unwrap().pending_status_known);
        press(&mut workspace, &command, KeyCode::Down);
        assert_eq!(workspace.agents.current().unwrap().session_id, "other");
        press(&mut workspace, &command, KeyCode::Up);
        press(&mut workspace, &command, KeyCode::Enter);
        finish_read(&mut workspace, &command);
        assert!(!workspace.history.is_empty());
        press(&mut workspace, &command, KeyCode::Esc);
        press(&mut workspace, &command, KeyCode::Char('P'));
        finish_read(&mut workspace, &command);
        finish_read(&mut workspace, &command);
        assert!(workspace_text(&mut workspace, 80, 24).contains("PROMPT BEFORE ENRICHMENT"));
        press(&mut workspace, &command, KeyCode::Esc);
        release.send(()).unwrap();
        take_refresh(&mut workspace);
        let selected = workspace.agents.current().unwrap();
        assert_eq!(selected.session_id, "selected");
        assert_eq!(
            selected.task_title.as_deref(),
            Some("Enriched selected title")
        );
        assert!(selected.pending_status_known && selected.review_status_known);
    });
}

#[test]
fn rapid_prompt_navigation_replaces_pending_reads_and_escape_rejects_late_text() {
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (sent, delivered) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut workspace = with_readers(
            scope,
            move |request, cancel| match request {
                WorkspaceRequest::Work(WorkCommand::Prompts(owner)) => {
                    let mut page = prompt_page(owner);
                    for (id, time) in [("oldest", 0), ("middle", 1)] {
                        let mut entry = page.entries[0].clone();
                        entry.event_id = id.into();
                        entry.timestamp = time;
                        page.entries.push(entry);
                    }
                    page.entries[0].timestamp = 2;
                    Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page)))
                }
                WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, mut delivery)) => {
                    match entry.event_id.as_str() {
                        "middle" => {
                            entered.send(cancel).unwrap();
                            blocked.recv_timeout(TEST_TIMEOUT).unwrap();
                            let result = reveal(&mut delivery, "STALE MIDDLE BODY");
                            sent.send(result.is_ok()).unwrap();
                            result
                        }
                        "prompt-event" => reveal(&mut delivery, "NEWEST BODY"),
                        _ => panic!("superseded queued read ran"),
                    }
                }
                _ => panic!("unexpected foreground read"),
            },
            |_, _| panic!("no scheduled refresh"),
        );
        let (command, _) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('P'));
        finish_read(&mut workspace, &command);
        finish_read(&mut workspace, &command);
        assert!(workspace_text(&mut workspace, 80, 24).contains("NEWEST BODY"));
        press(&mut workspace, &command, KeyCode::Char('['));
        let cancelled = started.recv_timeout(TEST_TIMEOUT).unwrap();
        let loading = workspace_text(&mut workspace, 80, 24);
        assert!(loading.contains("Loading prompt") && !loading.contains("NEWEST BODY"));
        for key in ['[', ']', ']'] {
            press(&mut workspace, &command, KeyCode::Char(key));
        }
        assert!(cancelled.load(Ordering::Acquire));
        assert_eq!(
            workspace.prompt_nav.as_ref().unwrap().selected_ordinal(),
            Some(3)
        );
        release.send(()).unwrap();
        assert!(!delivered.recv_timeout(TEST_TIMEOUT).unwrap());
        finish_read(&mut workspace, &command);
        let text = workspace_text(&mut workspace, 80, 24);
        assert!(text.contains("NEWEST BODY") && !text.contains("STALE MIDDLE BODY"));

        press(&mut workspace, &command, KeyCode::Char('['));
        let cancelled = started.recv_timeout(TEST_TIMEOUT).unwrap();
        press(&mut workspace, &command, KeyCode::Esc);
        assert!(cancelled.load(Ordering::Acquire));
        assert!(workspace.pending.is_none());
        assert_eq!(workspace.agents.current().unwrap().session_id, "selected");
        release.send(()).unwrap();
        assert!(!delivered.recv_timeout(TEST_TIMEOUT).unwrap());
        assert!(!workspace.accept_read(reader::Completion {
            finished: true,
            cancelled,
            result: Err("late read error".into()),
        }));
        assert!(!workspace_text(&mut workspace, 80, 24).contains("late read error"));
    });
}

#[test]
fn unavailable_prompt_text_is_inline_and_allows_adjacent_navigation() {
    std::thread::scope(|scope| {
        let mut workspace = with_readers(
            scope,
            |request, _| match request {
                WorkspaceRequest::Work(WorkCommand::Prompts(owner)) => {
                    let mut page = prompt_page(owner);
                    let mut previous = page.entries[0].clone();
                    previous.event_id = "available".into();
                    previous.timestamp = 0;
                    page.entries.push(previous);
                    Ok(WorkspaceResponse::Work(WorkResult::PromptHistory(page)))
                }
                WorkspaceRequest::Work(WorkCommand::RevealPrompt(entry, mut delivery))
                    if entry.event_id == "available" =>
                {
                    reveal(&mut delivery, "ADJACENT FIXTURE PROMPT")
                }
                WorkspaceRequest::Work(WorkCommand::RevealPrompt(_, _)) => {
                    Err("Selected source is unavailable".into())
                }
                _ => panic!("unexpected foreground read"),
            },
            |_, _| panic!("no scheduled refresh"),
        );
        let (command, _) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('P'));
        finish_read(&mut workspace, &command);
        finish_read(&mut workspace, &command);
        let text = workspace_text(&mut workspace, 80, 24);
        assert!(text.contains("Selected source is unavailable"));
        assert!(!text.contains("Loading prompt"));
        assert_eq!(workspace.focus(), keymap::Focus::PromptReader);
        press(&mut workspace, &command, KeyCode::Char('['));
        finish_read(&mut workspace, &command);
        let text = workspace_text(&mut workspace, 80, 24);
        assert!(text.contains("ADJACENT FIXTURE PROMPT"));
        assert!(!text.contains("Selected source is unavailable"));
        press(&mut workspace, &command, KeyCode::Esc);
        assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);
    });
}

#[test]
fn refresh_has_one_replacement_and_cancels_on_workspace_drop() {
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    std::thread::scope(|scope| {
        let mut runs = 0;
        let mut workspace = with_readers(
            scope,
            |_, _| panic!("no foreground read"),
            move |_, cancel| {
                runs += 1;
                assert!(runs <= 2, "superseded queued refresh ran");
                entered.send(cancel).unwrap();
                blocked.recv_timeout(TEST_TIMEOUT).unwrap();
                Ok(WorkspaceResponse::Sessions(catalog(Vec::new())))
            },
        );
        let (command, _) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('R'));
        let running = started.recv_timeout(TEST_TIMEOUT).unwrap();
        press(&mut workspace, &command, KeyCode::Char('R'));
        let queued = Arc::clone(&workspace.roster_refresh.as_ref().unwrap().0.0);
        press(&mut workspace, &command, KeyCode::Char('R'));
        let latest = Arc::clone(&workspace.roster_refresh.as_ref().unwrap().0.0);
        assert!(running.load(Ordering::Acquire));
        assert!(queued.load(Ordering::Acquire));
        release.send(()).unwrap();
        assert!(Arc::ptr_eq(
            &latest,
            &started.recv_timeout(TEST_TIMEOUT).unwrap()
        ));
        drop(workspace);
        assert!(latest.load(Ordering::Acquire));
        release.send(()).unwrap();
    });
}

#[test]
fn roster_movement_fences_old_inspector_and_refresh_completions() {
    std::thread::scope(|scope| {
        let mut workspace = with_readers(
            scope,
            |request, _| match request {
                WorkspaceRequest::History {
                    selection: HistorySelection::Session(_, _),
                    ..
                } => Ok(WorkspaceResponse::History(session_history_page(&[
                    "Inspector",
                ]))),
                _ => panic!("unexpected foreground read"),
            },
            |_, _| {
                Ok(WorkspaceResponse::Sessions(catalog(vec![session(
                    "harness.pi",
                    "stale",
                    "running",
                    None,
                )])))
            },
        );
        let (command, _) = mpsc::channel();
        press(&mut workspace, &command, KeyCode::Char('R'));
        let refresh = workspace
            .readers
            .as_ref()
            .unwrap()
            .refresh
            .wait_for_completion();
        press(&mut workspace, &command, KeyCode::Enter);
        let open = workspace
            .readers
            .as_ref()
            .unwrap()
            .foreground
            .wait_for_completion();
        press(&mut workspace, &command, KeyCode::Down);
        assert_eq!(workspace.agents.current().unwrap().session_id, "other");
        assert!(!workspace.accept_read(open));
        assert!(!workspace.accept_refresh(refresh));
        assert!(workspace.history.is_empty());
        press(&mut workspace, &command, KeyCode::Enter);
        finish_read(&mut workspace, &command);
        assert!(matches!(workspace.history.last().unwrap().selection,
            HistorySelection::Session(ref row, _) if row.session_id == "other"));
    });
}
