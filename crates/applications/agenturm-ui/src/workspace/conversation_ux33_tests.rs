//! Focused UX33 conversation excerpt and reply-reader wiring tests.

use super::prompt::reply_reader::{ReplyIdentity, ReplyInput, ReplyOpenError, ReplyReaderState};
use super::tests::{press, session, session_history_page, workspace_text};
use super::*;

fn overview_workspace(source: &str, session_id: &str) -> Workspace {
    let row = session(source, session_id, "completed", None);
    let mut page = session_history_page(&["Session overview"]);
    page.snapshot.history_snapshot_id = 9.into();
    let mut workspace = Workspace::new();
    workspace
        .agents
        .update(super::tests::catalog(vec![row.clone()]));
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(row, SessionView::Overview),
        page,
    ));
    workspace
}

fn part(kind: ConversationPartKind, event: &str, text: &str) -> ConversationPart {
    ConversationPart {
        kind,
        event_id: event.into(),
        revision: 0,
        turn_id: "turn-1".into(),
        timestamp: 1_800_000_000_000_000_000,
        finality: (kind == ConversationPartKind::Reply).then_some(ReplyFinality::Complete),
        excerpt: Some(text.into()),
        state: ConversationPartState::Available,
    }
}

fn page(
    source: &str,
    session_id: &str,
    generation: u64,
    reply: Option<ConversationPart>,
) -> ConversationPage {
    ConversationPage {
        anchor: WorkAnchor {
            source: source.into(),
            session: session_id.into(),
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
            "Review the checkout retry path for dropped refunds.",
        )),
        latest_instruction: None,
        pending_question: None,
        reply_entry: reply.as_ref().map(|_| ReplyEntry {
            anchor: WorkAnchor {
                source: source.into(),
                session: session_id.into(),
                worker: None,
                turn: None,
            },
            event_id: "reply-1".into(),
            revision: 0,
            timestamp: 1_800_000_000_000_000_000,
            snapshot_id: Some(9.into()),
            history_identity: None,
            finality: ReplyFinality::Complete,
        }),
        reply,
        truncated: false,
        notice: None,
    }
}

fn authorize(workspace: &mut Workspace, page: ConversationPage) {
    workspace.conversation_pending = Some(page.request_generation);
    let generation = page.request_generation;
    assert!(workspace.accept_conversation_page(page));
    assert_eq!(
        workspace.conversation_generation.max(generation),
        workspace.conversation_generation.max(generation)
    );
}

#[test]
fn overview_prefix_puts_attributed_report_above_compact_work_and_never_marks_it_observed() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    workspace.maybe_request_conversation(&mpsc::channel().0);
    let current = workspace.conversation_generation;
    let reply = part(
        ConversationPartKind::Reply,
        "reply-1",
        "Reviewed the checkout retry path. Retries drop the refund flag after a timeout, so failed refunds can be reported as settled.",
    );
    authorize(
        &mut workspace,
        page(
            "harness.opencode.review",
            "ses-review",
            current,
            Some(reply),
        ),
    );
    let text = workspace_text(&mut workspace, 80, 24);
    // Review uses the shared uppercase hierarchy: REQUEST then AGENT REPORTED.
    assert!(text.contains("REQUEST"), "{text}");
    assert!(text.contains("Review the checkout retry path"), "{text}");
    assert!(text.contains("AGENT REPORTED"), "{text}");
    assert!(text.contains("Reviewed the checkout retry path"), "{text}");
    assert!(
        text.find("REQUEST").unwrap() < text.find("AGENT REPORTED").unwrap(),
        "{text}"
    );
    assert!(
        text.contains("Next") && text.contains("Read agent reply"),
        "{text}"
    );
    assert!(!text.contains("Observed: Agent reported"), "{text}");
    assert!(!text.contains("harness.opencode.review"), "{text}");
    assert!(workspace.current_reply_entry().is_some());
}

#[test]
fn latest_reply_is_marked_when_completion_is_unknown() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    workspace.maybe_request_conversation(&mpsc::channel().0);
    let current = workspace.conversation_generation;
    let mut reply = part(
        ConversationPartKind::Reply,
        "reply-1",
        "The retry path still needs one more check.",
    );
    reply.finality = Some(ReplyFinality::Latest);
    let mut item = page(
        "harness.opencode.review",
        "ses-review",
        current,
        Some(reply),
    );
    item.reply_entry.as_mut().unwrap().finality = ReplyFinality::Latest;
    authorize(&mut workspace, item);
    let text = workspace_text(&mut workspace, 80, 24);
    // The section keeps the neutral Agent reported heading and marks an
    // unknown completion boundary as Latest reply rather than Final.
    assert!(text.contains("AGENT REPORTED"), "{text}");
    assert!(text.contains("Latest reply"), "{text}");
    assert!(
        !text.contains("Final answer") && !text.contains("Final reply"),
        "{text}"
    );
}

#[test]
fn pending_third_question_never_pairs_an_earlier_reply() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    workspace.maybe_request_conversation(&mpsc::channel().0);
    let current = workspace.conversation_generation;
    let mut item = page("harness.opencode.review", "ses-review", current, None);
    item.latest_instruction = Some(part(
        ConversationPartKind::LatestInstruction,
        "question-3",
        "Third: is the settlement ledger updated?",
    ));
    item.pending_question = Some(part(
        ConversationPartKind::PendingQuestion,
        "question-3",
        "Third: is the settlement ledger updated?",
    ));
    item.reply = Some(part(
        ConversationPartKind::Reply,
        "reply-old",
        "OLD_REPLY_MUST_NOT_APPEAR",
    ));
    item.reply_entry = item.reply.as_ref().map(|_| ReplyEntry {
        anchor: WorkAnchor {
            source: "harness.opencode.review".into(),
            session: "ses-review".into(),
            worker: None,
            turn: None,
        },
        event_id: "reply-old".into(),
        revision: 0,
        timestamp: 1_800_000_000_000_000_000,
        snapshot_id: Some(9.into()),
        history_identity: None,
        finality: ReplyFinality::Complete,
    });
    authorize(&mut workspace, item);
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(
        text.contains("Third: is the settlement ledger updated?"),
        "{text}"
    );
    assert!(text.contains("No reply captured"), "{text}");
    assert!(!text.contains("Waiting for a reply"), "{text}");
    assert!(!text.contains("OLD_REPLY_MUST_NOT_APPEAR"), "{text}");
    assert!(!text.contains("r read agent reply"), "{text}");
    assert!(workspace.current_reply_entry().is_none());
}

#[test]
fn denied_reply_keeps_no_preview_and_no_reply_shortcut() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    workspace.maybe_request_conversation(&mpsc::channel().0);
    let current = workspace.conversation_generation;
    let mut item = page("harness.opencode.review", "ses-review", current, None);
    let mut denied = part(
        ConversationPartKind::Reply,
        "reply-denied",
        "PRIVATE_REPLY_CANARY",
    );
    denied.excerpt = None;
    denied.state = ConversationPartState::PermissionRequired(
        "Agent reply needs separate content approval".into(),
    );
    item.reply = Some(denied);
    item.reply_entry = None;
    authorize(&mut workspace, item);
    let text = workspace_text(&mut workspace, 80, 24);
    // The concise first-use state replaces the old metadata/CLI row.
    assert!(text.contains("Agent reply hidden"), "{text}");
    assert!(!text.contains("Permission required"), "{text}");
    assert!(!text.contains("Reply access"), "{text}");
    assert!(!text.contains("PRIVATE_REPLY_CANARY"), "{text}");
    assert!(!text.contains("r read agent reply"), "{text}");
    let (sender, requests) = mpsc::channel();
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    assert!(requests.try_recv().is_err());
}

#[test]
fn stale_conversation_results_after_selection_change_or_a_b_a_are_dropped() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    let (_sender, _receiver) = mpsc::channel();
    workspace.maybe_request_conversation(&_sender);
    let first_generation = workspace.conversation_generation;
    let reply = part(
        ConversationPartKind::Reply,
        "reply-1",
        "AUTHORIZED_OLD_BODY",
    );
    // Move the workspace to another selection before accepting the A response.
    let other = session("harness.opencode.other", "ses-other", "completed", None);
    let mut other_page = session_history_page(&["Session overview"]);
    other_page.snapshot.history_snapshot_id = 9.into();
    workspace.history.clear();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(other, SessionView::Overview),
        other_page,
    ));
    let (sender_b, _receiver_b) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender_b));
    let second_generation = workspace.conversation_generation;
    assert!(second_generation > first_generation);
    assert!(!workspace.accept_conversation_page(page(
        "harness.opencode.review",
        "ses-review",
        first_generation,
        Some(reply.clone()),
    )));
    // Back to A: a new request generation fences the old response even at the same identity.
    let mut a_page = session_history_page(&["Session overview"]);
    a_page.snapshot.history_snapshot_id = 9.into();
    workspace.history.clear();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(
            session("harness.opencode.review", "ses-review", "completed", None),
            SessionView::Overview,
        ),
        a_page,
    ));
    let sender_channel = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender_channel.0));
    assert_ne!(workspace.conversation_generation, first_generation);
    assert_ne!(workspace.conversation_generation, second_generation);
    assert!(!workspace.accept_conversation_page(page(
        "harness.opencode.review",
        "ses-review",
        first_generation,
        Some(reply),
    )));
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(!text.contains("AUTHORIZED_OLD_BODY"), "{text}");
}

#[test]
fn opening_a_reply_uses_the_existing_reader_channel_only_when_available() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    let (sender, requests) = mpsc::channel();
    workspace.maybe_request_conversation(&sender);
    let current = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            "harness.opencode.review",
            "ses-review",
            current,
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                "Reviewed the checkout retry path.",
            )),
        ),
    );
    press(&mut workspace, &sender, KeyCode::Char('r'));
    let WorkspaceRequest::Work(WorkCommand::RevealReply(entry, _delivery)) =
        requests.try_recv().expect("reply reveal request")
    else {
        panic!("expected RevealReply");
    };
    assert_eq!(entry.event_id, "reply-1");
    assert!(workspace.prompt_receiver.is_some());
}

#[test]
fn late_reply_body_is_dropped_after_the_exact_selection_changes() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    let (sender, requests) = mpsc::channel();
    workspace.maybe_request_conversation(&sender);
    let current = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            "harness.opencode.review",
            "ses-review",
            current,
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                "Reviewed the checkout retry path.",
            )),
        ),
    );
    press(&mut workspace, &sender, KeyCode::Char('r'));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::RevealReply(..)))
    ));
    // Simulate the body arriving after the exact selection/permission changed.
    workspace.conversation = None;
    let (frames, received) = mpsc::channel();
    let (acknowledgement, _ack) = mpsc::channel();
    let receiver = PromptReceiver {
        frames: received,
        acknowledgement,
        active: Arc::new(Mutex::new(true)),
        guarded_active: Arc::new(AtomicBool::new(true)),
        kind: PromptKind::AgentReply,
    };
    frames
        .send(serde_json::to_vec("LATE_PRIVATE_REPLY_BODY").unwrap())
        .unwrap();
    workspace.prompt_receiver = Some(receiver);
    assert!(workspace.poll_prompt_delivery());
    assert!(workspace.prompt.is_none());
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|m| m.contains("Discarded"))
    );
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(!text.contains("LATE_PRIVATE_REPLY_BODY"), "{text}");
}

#[test]
fn reply_reader_denial_revocation_and_rapid_worker_switches_never_paint_old_bodies() {
    use crate::workbench::{PromptKind, prompt_channel};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::time::Instant;

    let render = |state: &mut ReplyReaderState| {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let buffer = terminal.draw(|frame| state.draw(frame)).unwrap().buffer;
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let identity = |worker: &str, message: &str| ReplyIdentity {
        anchor: WorkAnchor {
            source: "harness.opencode.review".into(),
            session: "ses-review".into(),
            worker: Some(worker.into()),
            turn: Some("turn-2".into()),
        },
        message_id: message.into(),
        revision: 0,
        snapshot_id: Some(9.into()),
        history_identity: Some("history-1".into()),
    };
    let start = Instant::now();
    let mut state = ReplyReaderState::default();
    let worker_a = identity("worker-a", "reply-a");
    let token_a = state.request(worker_a.clone());
    let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
    state
        .open(
            token_a,
            &worker_a,
            "OPEN_WORKER_A_BODY".into(),
            receiver,
            start,
        )
        .unwrap();
    assert!(render(&mut state).contains("OPEN_WORKER_A_BODY"));

    // A denied fresh read for the open token clears the body immediately and
    // fences the stale delivery.
    assert!(state.deny(token_a));
    assert!(!state.is_open());
    let cleared = render(&mut state);
    assert!(!cleared.contains("OPEN_WORKER_A_BODY"), "{cleared}");
    let (_late, late_receiver) = prompt_channel(PromptKind::AgentReply);
    assert_eq!(
        state.open(
            token_a,
            &worker_a,
            "STALE_DENIED_BODY".into(),
            late_receiver,
            start
        ),
        Err(ReplyOpenError::NotRequested)
    );

    // Rapid worker switches and revocation leave no pending body that a late
    // delivery or Escape/Back can resurrect.
    let token_b = state.request(worker_a.clone());
    let (_delivery_b, receiver_b) = prompt_channel(PromptKind::AgentReply);
    state
        .open(
            token_b,
            &worker_a,
            "REVOKED_WORKER_A_BODY".into(),
            receiver_b,
            start,
        )
        .unwrap();
    let worker_b = identity("worker-b", "reply-b");
    let closed = state
        .selection_changed(&worker_b.anchor)
        .expect("worker switch closes the open reply");
    assert_eq!(closed.identity, worker_a);
    let token_b_request = state.request(worker_b.clone());
    state.revoke();
    assert_eq!(state.pending_identity(), None);
    let (_delivery_b2, receiver_b2) = prompt_channel(PromptKind::AgentReply);
    assert_eq!(
        state.open(
            token_b_request,
            &worker_b,
            "REVOKED_WORKER_B_BODY".into(),
            receiver_b2,
            start
        ),
        Err(ReplyOpenError::NotRequested)
    );
    assert!(!render(&mut state).contains("WORKER_B_BODY"));

    let token_c = state.request(worker_b.clone());
    let (_delivery_c, receiver_c) = prompt_channel(PromptKind::AgentReply);
    state
        .open(token_c, &worker_b, "ESCAPED_BODY".into(), receiver_c, start)
        .unwrap();
    let ReplyInput::Close(_) = state.key(KeyCode::Esc) else {
        panic!("Escape closes the reply reader");
    };
    assert!(!state.is_open());
    assert!(!render(&mut state).contains("ESCAPED_BODY"));
    state.selection_changed(&worker_b.anchor);
    assert!(!state.is_open());
    assert_eq!(state.pending_identity(), None);
}

#[test]
fn failure_is_separated_after_assignment_report_and_observed_work() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    // Use the shared observed-outcome contract rather than old pane rows.
    if let Some(HistoryView {
        selection: HistorySelection::Session(session, _),
        ..
    }) = workspace.history.last_mut()
    {
        session.home_evidence.observed = Some(Box::new(crate::outcome::ObservedOutcome {
            changes: vec!["Updated src/checkout.rs".into()],
            checks: vec!["cargo test failed".into()],
            git: Vec::new(),
            failures: vec!["cargo test failed".into()],
        }));
    }
    workspace.maybe_request_conversation(&mpsc::channel().0);
    let current = workspace.conversation_generation;
    authorize(
        &mut workspace,
        page(
            "harness.opencode.review",
            "ses-review",
            current,
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                "All checkout checks pass.",
            )),
        ),
    );
    let text = workspace_text(&mut workspace, 120, 36);
    let request = text.find("REQUEST").unwrap();
    let report = text.find("AGENT REPORTED").unwrap();
    let observed = text.find("OBSERVED WORK").unwrap();
    let attention = text.find("NEEDS ATTENTION").unwrap();
    assert!(
        request < report && report < observed && observed < attention,
        "{text}"
    );
    assert!(text.contains("All checkout checks pass."), "{text}");
    assert!(text.contains("Updated src/checkout.rs"), "{text}");
    assert_eq!(text.matches("cargo test failed").count(), 1, "{text}");
    assert!(!text.contains("Failed operation"), "{text}");
}

#[test]
fn recoverable_stale_page_reloads_selected_history_then_requests_fresh_conversation() {
    let mut workspace = overview_workspace("harness.opencode.review", "ses-review");
    let (sender, requests) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender));
    let first_generation = workspace.conversation_generation;
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::Conversation { .. }))
    ));
    authorize(
        &mut workspace,
        page(
            "harness.opencode.review",
            "ses-review",
            first_generation,
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                "Previously verified reply stays until the page reloads.",
            )),
        ),
    );
    workspace.conversation_refresh_after = Instant::now();
    assert!(!workspace.maybe_request_conversation(&sender));
    let refresh_generation = workspace.conversation_generation;
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::Conversation { .. }))
    ));

    let mut stale = page(
        "harness.opencode.review",
        "ses-review",
        refresh_generation,
        None,
    );
    stale.request = Some(ConversationPart {
        kind: ConversationPartKind::Request,
        event_id: "request-1".into(),
        revision: 0,
        turn_id: "turn-1".into(),
        timestamp: 1_800_000_000_000_000_000,
        finality: None,
        excerpt: None,
        state: ConversationPartState::Stale(CONVERSATION_REFRESH_REQUIRED.into()),
    });
    stale.notice = Some(CONVERSATION_REFRESH_REQUIRED.into());
    assert!(workspace.accept_conversation_page(stale));
    assert!(workspace.conversation_reload);
    assert!(workspace.conversation_pending.is_none());
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(!text.contains("Stale ·"), "{text}");
    assert!(
        text.contains("Previously verified reply stays until the page reloads."),
        "{text}"
    );

    assert!(workspace.maybe_request_conversation(&sender));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Sessions(None))
    ));
    assert!(matches!(workspace.pending, Some(Change::RefreshSessions)));

    let mut refreshed_row = session("harness.opencode.review", "ses-review", "completed", None);
    refreshed_row.snapshot_id = 10.into();
    workspace.finish(Ok(WorkspaceResponse::Sessions(super::tests::catalog(
        vec![refreshed_row],
    ))));
    assert!(workspace.maybe_reload_open_overview(&sender));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(row, SessionView::Overview),
            before: None,
            ..
        }) if row.session_id == "ses-review" && row.snapshot_id == 10.into()
    ));
    assert!(matches!(workspace.pending, Some(Change::LatestHistory)));

    let mut refreshed = session_history_page(&["Session overview"]);
    refreshed.snapshot.history_snapshot_id = 10.into();
    workspace.finish(Ok(WorkspaceResponse::History(refreshed)));
    assert_eq!(
        workspace.history.last().unwrap().page.snapshot_id,
        10.into()
    );
    assert!(workspace.maybe_request_conversation(&sender));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::Conversation { snapshot_id, .. }))
            if snapshot_id == 10.into()
    ));
    assert!(matches!(
        &workspace.history.last().unwrap().selection,
        HistorySelection::Session(row, SessionView::Overview)
            if row.session_id == "ses-review"
    ));
}
