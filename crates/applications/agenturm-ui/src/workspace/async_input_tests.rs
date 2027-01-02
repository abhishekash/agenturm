//! Focused UX34-13 asynchronous input, generation, focus and resize tests.
//! These drive the Workspace boundary with deterministic synthetic pages.

use super::tests::{
    catalog, empty_history_page, press, session, session_history_page, workspace_text,
};
use super::*;
use crate::workbench::{
    ConversationPage, ConversationPart, ConversationPartKind, ConversationPartState, PromptKind,
    ReplyEntry, ReplyFinality,
};
use ratatui::{Terminal, backend::TestBackend};

fn titled_session(source: &str, id: &str, title: &str, state: &str, order: u64) -> RecordedSession {
    let mut row = session(source, id, state, None);
    row.task_title = Some(title.into());
    row.updated_at_unix_ns = order;
    row
}

fn evidence_activity_page(rows: usize) -> HistoryPage {
    let id = ExtensionId::parse("app.session-activity").unwrap();
    let mut page = session_history_page(&[]);
    page.snapshot.panes.insert(
        id.clone(),
        agenturm_kernel::PaneModel {
            title: "Activity".into(),
            rows: Vec::new(),
        },
    );
    page.initial_pane = Some(id.clone());
    let evidence = (0..rows)
        .map(|index| crate::EvidenceRow {
            cells: vec![
                format!("row {index:02}"),
                if index % 2 == 0 { "write" } else { "read" }.into(),
            ],
            details: vec![MetricRow {
                label: "Detail".into(),
                value: format!("Event detail {index:02}"),
            }],
        })
        .collect();
    page.evidence_tables.insert(
        id,
        crate::EvidenceSpec {
            title: "Activity",
            inspector: "Event detail",
            columns: &[("Event", 20), ("Action", 10)],
            empty: "No activity",
        }
        .table(evidence),
    );
    page
}

#[test]
fn rapid_selection_a_b_c_discards_delayed_older_pages() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![
        titled_session("harness.codex", "a", "Alpha task", "running", 3),
        titled_session("harness.codex", "b", "Beta task", "running", 2),
        titled_session("harness.codex", "c", "Gamma task", "running", 1),
    ]));
    assert_eq!(workspace.agents.current().unwrap().session_id, "a");

    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let WorkspaceRequest::History {
        selection: HistorySelection::Session(row, _),
        ..
    } = requests.try_recv().unwrap()
    else {
        panic!("A open request");
    };
    assert_eq!(row.session_id, "a");

    // Selection B is immediate while A is still pending, and supersedes A.
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert_eq!(workspace.agents.current().unwrap().session_id, "b");
    assert!(
        workspace.pending.is_none(),
        "selection change must not leave A pending against B"
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let WorkspaceRequest::History {
        selection: HistorySelection::Session(row, _),
        ..
    } = requests.try_recv().unwrap()
    else {
        panic!("B open request");
    };
    assert_eq!(row.session_id, "b");

    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert_eq!(workspace.agents.current().unwrap().session_id, "c");
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let WorkspaceRequest::History {
        selection: HistorySelection::Session(row, _),
        ..
    } = requests.try_recv().unwrap()
    else {
        panic!("C open request");
    };
    assert_eq!(row.session_id, "c");

    // Delayed A and B responses arrive before C in ordered-lane FIFO order.
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "STALE_A_PAGE",
    ]))));
    assert!(
        workspace.history.is_empty(),
        "stale A must not paint under C"
    );
    assert!(
        workspace.pending.is_some(),
        "stale A must not clear C's pending request"
    );
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "STALE_B_PAGE",
    ]))));
    assert!(
        workspace.history.is_empty(),
        "stale B must not paint under C"
    );
    assert!(workspace.pending.is_some());
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "CURRENT_C_PAGE",
    ]))));
    assert_eq!(workspace.history.len(), 1);
    match &workspace.history[0].selection {
        HistorySelection::Session(row, SessionView::Overview) => {
            assert_eq!(row.session_id, "c")
        }
        other => panic!("unexpected selection {other:?}"),
    }
    let rendered = workspace_text(&mut workspace, 100, 30);
    assert!(rendered.contains("CURRENT_C_PAGE"), "{rendered}");
    assert!(!rendered.contains("STALE_A_PAGE"), "{rendered}");
    assert!(!rendered.contains("STALE_B_PAGE"), "{rendered}");
    assert!(workspace.message.is_none(), "{:?}", workspace.message);
}

#[test]
fn ordinary_navigation_during_loading_supersedes_and_is_not_dropped() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![titled_session(
        "harness.codex",
        "a",
        "Alpha task",
        "running",
        3,
    )]));

    assert!(!press(&mut workspace, &sender, KeyCode::Char('2')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Activity),
            ..
        })
    ));
    assert!(workspace.pending.is_some());

    // A second destination key must request immediately, not be discarded.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('4')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::All(WorkspaceView::Traces),
            ..
        })
    ));
    assert!(matches!(
        workspace.pending,
        Some(Change::Navigate(HistorySelection::All(
            WorkspaceView::Traces
        )))
    ));

    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "STALE_ACTIVITY",
    ]))));
    assert!(workspace.history.is_empty());
    assert!(workspace.pending.is_some());
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "CURRENT_TRACES",
    ]))));
    assert_eq!(workspace.history.len(), 1);
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::All(WorkspaceView::Traces)
    ));
    let rendered = workspace_text(&mut workspace, 100, 30);
    assert!(rendered.contains("CURRENT_TRACES"), "{rendered}");
    assert!(!rendered.contains("STALE_ACTIVITY"), "{rendered}");

    // Opening a session while a refresh is pending also supersedes cleanly.
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![titled_session(
        "harness.codex",
        "a",
        "Alpha task",
        "running",
        3,
    )]));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('R')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Sessions(None))
    ));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, _),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::Sessions(catalog(vec![
        titled_session("harness.codex", "other", "Other", "running", 9),
    ]))));
    assert!(workspace.pending.is_some());
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "OPENED_SESSION",
    ]))));
    assert_eq!(workspace.history.len(), 1);
    assert!(
        workspace_text(&mut workspace, 100, 30).contains("OPENED_SESSION"),
        "{}",
        workspace_text(&mut workspace, 100, 30)
    );
}

#[test]
fn escape_cancels_pending_navigation_and_late_page_is_dropped() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![titled_session(
        "harness.codex",
        "a",
        "Alpha task",
        "running",
        3,
    )]));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    let _ = requests.try_recv().unwrap();
    assert!(workspace.pending.is_some());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.pending.is_none());
    assert!(workspace.message.is_none());
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "LATE_CANCELLED_PAGE",
    ]))));
    assert!(workspace.history.is_empty());
    let rendered = workspace_text(&mut workspace, 80, 24);
    assert!(!rendered.contains("LATE_CANCELLED_PAGE"), "{rendered}");
}

fn overview_page_with_reply(generation: u64) -> ConversationPage {
    let part = |kind: ConversationPartKind, event: &str, text: &str| ConversationPart {
        kind,
        event_id: event.into(),
        revision: 0,
        turn_id: "turn-1".into(),
        timestamp: 1,
        finality: (kind == ConversationPartKind::Reply).then_some(ReplyFinality::Complete),
        excerpt: Some(text.into()),
        state: ConversationPartState::Available,
    };
    let reply = part(ConversationPartKind::Reply, "reply-1", "REPLY_EXCERPT");
    ConversationPage {
        anchor: WorkAnchor {
            source: "harness.codex".into(),
            session: "a".into(),
            worker: None,
            turn: None,
        },
        snapshot_id: 9.into(),
        request_generation: generation,
        history_identity: None,
        access: None,
        request: Some(part(
            ConversationPartKind::Request,
            "request-1",
            "Check the retry path.",
        )),
        latest_instruction: None,
        pending_question: None,
        reply_entry: Some(ReplyEntry {
            anchor: WorkAnchor {
                source: "harness.codex".into(),
                session: "a".into(),
                worker: None,
                turn: None,
            },
            event_id: "reply-1".into(),
            revision: 0,
            timestamp: 1,
            snapshot_id: Some(9.into()),
            history_identity: None,
            finality: ReplyFinality::Complete,
        }),
        reply: Some(reply),
        truncated: false,
        notice: None,
    }
}

fn overview_workspace() -> Workspace {
    let row = titled_session("harness.codex", "a", "Alpha task", "completed", 3);
    let mut page = session_history_page(&["Session overview"]);
    page.snapshot.history_snapshot_id = 9.into();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![row.clone()]));
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(row, SessionView::Overview),
        page,
    ));
    workspace
}

#[test]
fn escape_closes_pending_reply_excerpt_before_the_history_list() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = overview_workspace();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv().unwrap();
    workspace.conversation_pending = Some(generation);
    assert!(workspace.accept_conversation_page(overview_page_with_reply(generation)));
    assert!(workspace.current_reply_entry().is_some());

    press(&mut workspace, &sender, KeyCode::Char('r'));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::RevealReply(..)))
    ));
    assert!(workspace.pending_reply.is_some());
    assert!(workspace.prompt.is_none());

    // First Escape cancels only the pending reply/excerpt layer.
    press(&mut workspace, &sender, KeyCode::Esc);
    assert!(workspace.pending_reply.is_none());
    assert!(workspace.prompt_receiver.is_none());
    assert_eq!(workspace.history.len(), 1);
    assert!(matches!(
        workspace.history[0].selection,
        HistorySelection::Session(_, SessionView::Overview)
    ));
    // The late response for the cancelled reply cannot open or pop anything.
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
        String::new(),
    ))));
    assert!(workspace.prompt.is_none());
    assert_eq!(workspace.history.len(), 1);
    // The full reader never opened; only the overview excerpt layer remains.
    let rendered = workspace_text(&mut workspace, 80, 24);
    assert!(rendered.contains("REPLY_EXCERPT"), "{rendered}");
    // Second Escape leaves the history list only.
    press(&mut workspace, &sender, KeyCode::Esc);
    assert!(workspace.history.is_empty());
}

#[test]
fn stale_reply_body_is_discarded_after_the_exact_selection_changes() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = overview_workspace();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv().unwrap();
    workspace.conversation_pending = Some(generation);
    assert!(workspace.accept_conversation_page(overview_page_with_reply(generation)));
    press(&mut workspace, &sender, KeyCode::Char('r'));
    let WorkspaceRequest::Work(WorkCommand::RevealReply(entry, _delivery)) =
        requests.try_recv().unwrap()
    else {
        panic!("reply reveal");
    };
    assert_eq!(entry.event_id, "reply-1");
    let _old_receiver = workspace.prompt_receiver.take().unwrap();

    // Switch to another exact session and back to the same identity: the old
    // delivery belongs to the prior generation and must never paint.
    let other = titled_session("harness.codex", "b", "Beta task", "completed", 2);
    let mut other_page = session_history_page(&["Session overview"]);
    other_page.snapshot.history_snapshot_id = 9.into();
    workspace.history.clear();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(other, SessionView::Overview),
        other_page,
    ));
    workspace.reset_conversation();
    let mut back_page = session_history_page(&["Session overview"]);
    back_page.snapshot.history_snapshot_id = 9.into();
    workspace.history.clear();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(
            titled_session("harness.codex", "a", "Alpha task", "completed", 3),
            SessionView::Overview,
        ),
        back_page,
    ));
    assert!(workspace.pending_reply.is_none());
    // A late frame arriving after the exact selection changed is consumed and
    // dropped without opening the reader or painting its text.
    let (frames, received) = mpsc::channel();
    frames
        .send(serde_json::to_vec("STALE_REPLY_BODY").unwrap())
        .unwrap();
    let (acknowledgement, _ack) = mpsc::channel();
    workspace.prompt_receiver = Some(PromptReceiver {
        frames: received,
        acknowledgement,
        active: Arc::new(Mutex::new(true)),
        guarded_active: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        kind: PromptKind::AgentReply,
    });
    assert!(workspace.poll_prompt_delivery());
    assert!(workspace.prompt.is_none());
    let rendered = workspace_text(&mut workspace, 80, 24);
    assert!(!rendered.contains("STALE_REPLY_BODY"), "{rendered}");
    assert!(!rendered.contains("REPLY_EXCERPT"), "{rendered}");
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|m| m.contains("Discarded"))
    );
}

#[test]
fn modal_overlays_preserve_text_focus_and_reader_close_restores_history_focus() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![titled_session(
        "harness.codex",
        "a",
        "Alpha task",
        "running",
        3,
    )]));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "alpha".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
    assert!(workspace.help.is_open());
    assert_eq!(workspace.focus(), keymap::Focus::Help);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert_eq!(workspace.focus(), keymap::Focus::AgentSearch);
    assert!(workspace.agents.editing);
    assert_eq!(workspace.agents.search, "alpha");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(workspace.focus(), keymap::Focus::CommandCenter);

    let mut history = overview_workspace();
    history.history.push(HistoryView::new(
        HistorySelection::All(WorkspaceView::Activity),
        evidence_activity_page(8),
    ));
    // Keep the top history page; set up search draft focus.
    let history_page = history.history.pop().unwrap();
    history.history.clear();
    history.history.push(history_page);
    assert!(!press(&mut history, &sender, KeyCode::Char('/')));
    for ch in "write".chars() {
        assert!(!press(&mut history, &sender, KeyCode::Char(ch)));
    }
    assert_eq!(history.focus(), keymap::Focus::HistorySearch);
    assert!(!press(&mut history, &sender, KeyCode::F(1)));
    assert!(history.help.is_open());
    assert!(!press(&mut history, &sender, KeyCode::Esc));
    assert!(!history.help.is_open());
    assert_eq!(history.focus(), keymap::Focus::HistorySearch);
    {
        let view = history.history.last().unwrap();
        assert!(view.page.ui.evidence_filter_editing());
    }
    assert!(!press(&mut history, &sender, KeyCode::Esc));
    assert!(
        !history
            .history
            .last()
            .unwrap()
            .page
            .ui
            .evidence_filter_editing()
    );

    // Async private delivery opens the reader modal; closing it restores the
    // underlying history focus without popping the list.
    let (_delivery, receiver) = prompt_channel(PromptKind::User);
    let (frames, received) = mpsc::channel();
    let (acknowledgement, _ack) = mpsc::channel();
    let async_receiver = PromptReceiver {
        frames: received,
        acknowledgement,
        active: Arc::new(Mutex::new(true)),
        guarded_active: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        kind: PromptKind::User,
    };
    frames
        .send(serde_json::to_vec("ASYNC_PROMPT_BODY").unwrap())
        .unwrap();
    let _ = receiver;
    history.prompt_receiver = Some(async_receiver);
    assert!(history.poll_prompt_delivery());
    assert!(history.prompt.is_some());
    assert_eq!(history.focus(), keymap::Focus::PrivatePrompt);
    assert!(!press(&mut history, &sender, KeyCode::Esc));
    assert!(history.prompt.is_none());
    assert_eq!(history.focus(), keymap::Focus::HistoryTable);
    assert_eq!(history.history.len(), 1);
    assert!(!workspace_text(&mut history, 80, 24).contains("ASYNC_PROMPT_BODY"));
    let _ = requests.try_recv();
}

#[test]
fn escape_closes_one_layer_at_a_time_overlay_search_detail_list() {
    let (sender, _requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.history.push(HistoryView::new(
        HistorySelection::All(WorkspaceView::Activity),
        evidence_activity_page(8),
    ));
    workspace.history[0].page.ui.set_viewport(100, 30);

    // Commit a search filter.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "write".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert_eq!(
        workspace.history.last().unwrap().page.ui.evidence_visible(),
        Some(&[0, 2, 4, 6][..])
    );

    // Overlay over search draft: help closes first.
    assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
    assert!(workspace.help.is_open());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert_eq!(workspace.history.len(), 1);

    // Search draft closes without clearing the committed query or list.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    assert!(
        workspace
            .history
            .last()
            .unwrap()
            .page
            .ui
            .evidence_filter_editing()
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(
        !workspace
            .history
            .last()
            .unwrap()
            .page
            .ui
            .evidence_filter_editing()
    );
    assert_eq!(
        workspace.history.last().unwrap().page.ui.evidence_visible(),
        Some(&[0, 2, 4, 6][..])
    );
    assert_eq!(workspace.history.len(), 1);

    // Row detail closes without clearing the committed query or popping.
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(
        workspace
            .history
            .last()
            .unwrap()
            .page
            .ui
            .evidence_inspection
            .is_some()
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(
        workspace
            .history
            .last()
            .unwrap()
            .page
            .ui
            .evidence_inspection
            .is_none()
    );
    assert_eq!(
        workspace.history.last().unwrap().page.ui.evidence_visible(),
        Some(&[0, 2, 4, 6][..])
    );
    assert_eq!(workspace.history.len(), 1);

    // Committed search clears next; only then does Escape leave the page.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert_eq!(
        workspace.history.last().unwrap().page.ui.evidence_visible(),
        None
    );
    assert_eq!(workspace.history.len(), 1);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.history.is_empty());
}

#[test]
fn search_typing_never_triggers_global_shortcuts() {
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.agents.update(catalog(vec![titled_session(
        "harness.codex",
        "a",
        "Alpha task",
        "running",
        3,
    )]));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "gq4?:mpIQNxX ".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(workspace.agents.editing);
    assert_eq!(workspace.agents.search, "gq4?:mpIQNxX ");
    assert!(requests.try_recv().is_err());
    assert!(!workspace.help.is_open() && !workspace.palette.is_open());
    assert!(!workspace.agents.paused);
    assert!(workspace.history.is_empty());
    assert_eq!(workspace.agents.filter, Filter::All);
    assert_eq!(workspace.agents.time_scope, TimeScope::History);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));

    // History evidence filter owns the same printable keys, including `g`
    // which would otherwise open permission history from a turn review.
    let (sender, requests) = mpsc::channel();
    let mut workspace = Workspace::new();
    workspace.history.push(HistoryView::new(
        HistorySelection::All(WorkspaceView::Activity),
        evidence_activity_page(8),
    ));
    workspace.history[0].page.ui.set_viewport(100, 30);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "gq4?:mpIQNxX".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    {
        let view = workspace.history.last().unwrap();
        assert!(view.page.ui.evidence_filter_editing());
        assert!(
            view.page
                .ui
                .evidence_filter_label()
                .unwrap()
                .contains("gq4?:mpIQNxX")
        );
    }
    assert!(requests.try_recv().is_err());
    assert!(!workspace.help.is_open() && !workspace.palette.is_open());
    assert_eq!(workspace.history.len(), 1);
}

#[test]
fn resize_preserves_roster_query_filter_selection_and_evidence_scroll() {
    let mut workspace = Workspace::new();
    let rows = (0..36)
        .map(|index| {
            let state = if index % 3 == 0 { "failed" } else { "running" };
            titled_session(
                "harness.codex",
                &format!("row-{index:02}"),
                &format!("Resize task {index:02}"),
                state,
                100 - index as u64,
            )
        })
        .collect();
    workspace.agents.update(catalog(rows));
    let (sender, _) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "resize task".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    workspace.agents.session_scope = None;
    workspace.set_filter(Filter::Attention);
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    let selected = workspace.agents.current().map(session_key);
    let query = workspace.agents.search.clone();
    let filter = workspace.agents.filter;
    let scope = workspace.agents.session_scope.clone();
    assert_eq!(
        workspace
            .agents
            .visible
            .iter()
            .filter(|row| {
                workspace.agents.catalog.as_ref().unwrap().sessions[row.index]
                    .session_id
                    .starts_with("row-")
            })
            .count(),
        12
    );
    for (width, height) in [(120, 32), (80, 24), (60, 18), (140, 40), (80, 24)] {
        let text = workspace_text(&mut workspace, width, height);
        assert!(text.contains("Resize task"), "{width}x{height}: {text}");
        assert_eq!(workspace.agents.current().map(session_key), selected);
        assert_eq!(workspace.agents.search, query);
        assert_eq!(workspace.agents.filter, filter);
        assert_eq!(workspace.agents.session_scope, scope);
        let chosen = workspace
            .agents
            .current()
            .unwrap()
            .task_title
            .as_deref()
            .unwrap();
        assert!(
            text.contains(chosen),
            "{chosen} not visible at {width}x{height}: {text}"
        );
    }

    // Evidence filter, selected row and reading anchor survive resize round-trip.
    let mut history = Workspace::new();
    history.history.push(HistoryView::new(
        HistorySelection::All(WorkspaceView::Activity),
        evidence_activity_page(60),
    ));
    history.history[0].page.ui.set_viewport(80, 18);
    let (sender, _) = mpsc::channel();
    assert!(!press(&mut history, &sender, KeyCode::Char('/')));
    for ch in "write".chars() {
        assert!(!press(&mut history, &sender, KeyCode::Char(ch)));
    }
    assert!(!press(&mut history, &sender, KeyCode::Enter));
    for _ in 0..8 {
        assert!(!press(&mut history, &sender, KeyCode::Down));
    }
    let visible_before = history
        .history
        .last()
        .unwrap()
        .page
        .ui
        .evidence_visible()
        .unwrap()
        .to_vec();
    let actual_before = history
        .history
        .last()
        .unwrap()
        .page
        .ui
        .evidence_actual_row();
    let _ = workspace_text(&mut history, 120, 40);
    let _ = workspace_text(&mut history, 60, 18);
    let _ = workspace_text(&mut history, 80, 18);
    let view = history.history.last().unwrap();
    assert_eq!(
        view.page.ui.evidence_visible().unwrap(),
        visible_before.as_slice()
    );
    assert_eq!(view.page.ui.evidence_actual_row(), actual_before);
    assert!(view.page.ui.evidence_filter_editing() == false);
    assert!(
        view.page
            .ui
            .evidence_filter_label()
            .unwrap()
            .contains("write")
    );

    // Generic pane scroll keeps its reading anchor through a resize round-trip.
    let mut page = empty_history_page();
    let id = ExtensionId::parse("app.session-pane").unwrap();
    page.snapshot.panes.insert(
        id.clone(),
        agenturm_kernel::PaneModel {
            title: "Pane".into(),
            rows: (0..80)
                .map(|index| MetricRow {
                    label: format!("Row {index:02}"),
                    value: "long value that wraps at narrow width ".repeat(4),
                })
                .collect(),
        },
    );
    page.initial_pane = Some(id);
    let mut pane_workspace = Workspace::new();
    pane_workspace.history.push(HistoryView::new(
        HistorySelection::All(WorkspaceView::Activity),
        page,
    ));
    pane_workspace.history[0].page.ui.set_viewport(80, 18);
    for _ in 0..24 {
        pane_workspace.history[0].page.ui.scroll_down();
    }
    let scroll = pane_workspace.history[0].page.ui.scroll;
    assert!(scroll > 0);
    let _ = workspace_text(&mut pane_workspace, 120, 48);
    let _ = workspace_text(&mut pane_workspace, 60, 18);
    let _ = workspace_text(&mut pane_workspace, 80, 18);
    assert_eq!(
        pane_workspace.history[0].page.ui.scroll, scroll,
        "pane scroll anchor must survive a resize round-trip"
    );
}

#[test]
fn prompt_search_help_overlay_and_resize_preserve_query_and_focus() {
    let row = titled_session("harness.codex", "a", "Alpha task", "completed", 3);
    let anchor = WorkAnchor::from(&row);
    let mut workspace = Workspace::new();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(row, SessionView::Overview),
        session_history_page(&["Session overview"]),
    ));
    let mut nav = prompt::PromptNavigator::new(prompt::PromptScope::session(
        &anchor,
        prompt::PromptCapture::Unknown,
    ));
    let token = nav.begin_load();
    let request = prompt::PromptRequest {
        anchor: anchor.clone(),
        event_id: "event-1".into(),
        revision: 0,
        observed_at_unix_ns: 1,
        snapshot_id: None,
        history_identity: None,
        title: Some("First request".into()),
    };
    assert!(nav.accept_page(token, vec![request], prompt::PromptPageMeta::default()));
    workspace.prompt_nav = Some(nav);
    let (sender, _requests) = mpsc::channel();

    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in "why".chars() {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(workspace.prompt_nav.as_ref().unwrap().search_editing());
    assert!(!press(&mut workspace, &sender, KeyCode::F(1)));
    assert!(workspace.help.is_open());
    assert_eq!(workspace.focus(), keymap::Focus::Help);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert_eq!(workspace.focus(), keymap::Focus::PromptNavigator);
    let nav = workspace.prompt_nav.as_ref().unwrap();
    assert!(nav.search_editing());
    assert!(nav.search_status_line().unwrap().contains("/why_"));
    // Resize while search is active keeps the query and editing focus.
    let _ = workspace_text(&mut workspace, 80, 24);
    let _ = workspace_text(&mut workspace, 120, 32);
    let nav = workspace.prompt_nav.as_ref().unwrap();
    assert!(nav.search_editing());
    assert!(nav.search_status_line().unwrap().contains("/why_"));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('?')));
    assert!(!workspace.help.is_open());
    assert!(
        workspace
            .prompt_nav
            .as_ref()
            .unwrap()
            .search_status_line()
            .unwrap()
            .contains("/why?_")
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    let nav = workspace.prompt_nav.as_ref().unwrap();
    assert!(!nav.search_active());
    assert_eq!(nav.selected_ordinal(), Some(1));
}

#[test]
fn prompt_reader_keeps_scroll_anchor_across_resize_round_trip() {
    let text = (0..60)
        .map(|index| format!("Line {index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_delivery, receiver) = prompt_channel(PromptKind::User);
    let mut screen = PromptScreen::new(text, receiver, Instant::now());
    let render = |screen: &mut PromptScreen, width, height| {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
    };
    render(&mut screen, 80, 18);
    screen.key(KeyCode::End);
    let before = screen.first_visible_line().map(str::to_owned);
    assert!(before.is_some());
    render(&mut screen, 120, 48);
    render(&mut screen, 60, 18);
    render(&mut screen, 80, 18);
    assert_eq!(screen.first_visible_line().map(str::to_owned), before);
}
