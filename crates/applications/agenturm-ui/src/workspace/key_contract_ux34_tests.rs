//! UX34 keyboard contract tests: registry resolution, contextual availability,
//! search/modal/reader ownership, Esc layering and visible destinations.

use super::tests::{catalog, press, session, session_history_page, workspace_text};
use super::*;
use crossterm::event::{KeyCode, KeyModifiers};

fn key(code: KeyCode) -> event::KeyEvent {
    event::KeyEvent::new(code, KeyModifiers::NONE)
}

fn review_context_page() -> HistoryPage {
    let id = ExtensionId::parse("app.session-review").unwrap();
    let mut page = session_history_page(&[]);
    page.history_identity = Some("review-history".into());
    page.snapshot.history_snapshot_id = 9.into();
    page.snapshot.panes.insert(
        id.clone(),
        agenturm_kernel::PaneModel {
            title: "Review".into(),
            rows: vec![MetricRow {
                label: "Checks".into(),
                value: "1 passed".into(),
            }],
        },
    );
    page.initial_pane = Some(id.clone());
    page.review_pane = Some(id);
    page
}

fn workspace_with_row() -> Workspace {
    let mut workspace = Workspace::new();
    let mut row = session("harness.opencode.ux34", "ses-ux34", "completed", None);
    row.task_title = Some("Checkout review".into());
    workspace.agents.update(catalog(vec![row]));
    workspace
}

fn overview_workspace(access: Option<ConversationAccess>, reply: bool) -> Workspace {
    let mut workspace = workspace_with_row();
    let mut page = session_history_page(&["Session overview"]);
    page.snapshot.history_snapshot_id = 9.into();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(
            session("harness.opencode.ux34", "ses-ux34", "completed", None),
            SessionView::Overview,
        ),
        page,
    ));
    if reply || access.is_some() {
        workspace.conversation_pending = Some(1);
        let anchor = WorkAnchor {
            source: "harness.opencode.ux34".into(),
            session: "ses-ux34".into(),
            worker: None,
            turn: None,
        };
        let conversation = ConversationPage {
            anchor: anchor.clone(),
            snapshot_id: 9.into(),
            request_generation: 1,
            history_identity: None,
            access,
            request: Some(ConversationPart {
                kind: ConversationPartKind::Request,
                event_id: "request-1".into(),
                revision: 0,
                turn_id: "turn-1".into(),
                timestamp: 10,
                finality: None,
                excerpt: Some("Review the checkout retry path.".into()),
                state: ConversationPartState::Available,
            }),
            latest_instruction: None,
            pending_question: None,
            reply: reply.then(|| ConversationPart {
                kind: ConversationPartKind::Reply,
                event_id: "reply-1".into(),
                revision: 0,
                turn_id: "turn-1".into(),
                timestamp: 11,
                finality: Some(ReplyFinality::Complete),
                excerpt: Some("Restore the refund flag before retrying.".into()),
                state: ConversationPartState::Available,
            }),
            reply_entry: reply.then(|| ReplyEntry {
                anchor,
                event_id: "reply-1".into(),
                revision: 0,
                timestamp: 11,
                snapshot_id: Some(9.into()),
                history_identity: None,
                finality: ReplyFinality::Complete,
            }),
            truncated: false,
            notice: None,
        };
        assert!(workspace.accept_conversation_page(conversation));
    }
    workspace
}

fn conversation_access() -> ConversationAccess {
    ConversationAccess {
        source_id: "harness.opencode.ux34".into(),
        content_kind: "opencode.assistant_text".into(),
        source_label: "Configured source".into(),
        permits: "Shows visible agent answer text only".into(),
        revoke_hint: "agenturm content revoke".into(),
        grant_hint: "agenturm content grant".into(),
        can_grant: true,
        granted: false,
    }
}

#[test]
fn advertised_bindings_resolve_to_their_action_in_every_declared_context() {
    for action in keymap::ACTIONS {
        for context in action.contexts {
            if *context == keymap::Context::Workbench {
                // Workflow, task and handoff subviews resolve conflicts from
                // runtime state in Workbench::key.
                continue;
            }
            for binding in action.bindings.iter().filter(|binding| binding.advertised) {
                let event = match binding.key {
                    keymap::KeyPattern::Plain(code) => key(code),
                    keymap::KeyPattern::Ctrl(ch) => {
                        event::KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
                    }
                    keymap::KeyPattern::Alt(code) => event::KeyEvent::new(code, KeyModifiers::ALT),
                };
                assert_eq!(
                    keymap::action_for_key(*context, event).map(|found| found.id),
                    Some(action.id),
                    "{} key {:?} in {context:?} must resolve to the same action",
                    action.id,
                    binding.label
                );
            }
        }
    }
}

#[test]
fn agents_primary_keys_work_and_search_owns_its_keys() {
    let mut workspace = workspace_with_row();
    let (sender, requests) = mpsc::channel();
    let screen = workspace_text(&mut workspace, 80, 24);
    assert!(screen.contains("Checkout review"), "{screen}");

    // Up/Down select; unavailable reply explains itself instead of a no-op.
    assert!(!press(&mut workspace, &sender, KeyCode::Down));
    assert!(!press(&mut workspace, &sender, KeyCode::Up));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Overview"))
    );
    assert!(requests.try_recv().is_err());

    // c opens Changes for the exact selected session.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('c')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(ref row, SessionView::Changes),
            ..
        }) if row.session_id == "ses-ux34"
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Changes",
    ]))));
    // Esc returns one layer to the roster.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.history.is_empty());

    // Space marks the selected review version reviewed.
    assert!(!press(&mut workspace, &sender, KeyCode::Char(' ')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::MarkReviewed(ref row)) if row.session_id == "ses-ux34"
    ));
    workspace.finish(Ok(WorkspaceResponse::ReviewSaved));
    assert!(workspace.agents.current().is_some_and(|row| row.reviewed));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Review saved"))
    );

    // Typing in search never triggers globals, help, palette or quit.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('/')));
    for ch in ['q', '?', 'r', 'c', 's', 'a', ' '] {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
        assert!(!workspace.help.is_open());
        assert!(!workspace.palette.is_open());
    }
    assert!(workspace.agents.editing);
    assert_eq!(workspace.agents.search, "q?rcsa ");
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.agents.editing);
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.agents.search.is_empty());

    // Ctrl+P opens the palette; q in its search is literal.
    assert!(!workspace.key(
        &sender,
        event::KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)
    ));
    assert!(workspace.palette.is_open());
    assert!(!press(&mut workspace, &sender, KeyCode::Char('q')));
    assert_eq!(workspace.palette.query(), "q");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.palette.is_open());
    // At the root q quits.
    assert!(press(&mut workspace, &sender, KeyCode::Char('q')));
}

#[test]
fn overview_primary_keys_reply_access_help_and_esc_layers() {
    let mut workspace = overview_workspace(Some(conversation_access()), true);
    let (sender, requests) = mpsc::channel();
    let screen = workspace_text(&mut workspace, 80, 24);
    assert!(screen.contains("r read agent reply"), "{screen}");

    // r opens the reply reader; the reader owns its keys and Esc closes one layer.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::RevealReply(..)))
    ));
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
        String::new(),
    ))));
    workspace.prompt_receiver = None;
    let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
    workspace.prompt = Some(PromptScreen::new_agent_reply(
        "Reply body marker".into(),
        receiver,
        Instant::now(),
    ));
    let reader = workspace_text(&mut workspace, 80, 24);
    assert!(reader.contains("Agent reply"), "{reader}");
    assert!(reader.contains("Reply body marker"), "{reader}");
    // Typing does not reach shell globals while the reader is open.
    for ch in ['c', 's', 'r', 'a', ' '] {
        assert!(!press(&mut workspace, &sender, KeyCode::Char(ch)));
    }
    assert!(workspace.history.len() == 1);
    assert!(!workspace.assistant_access.is_open());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.prompt.is_none());
    assert_eq!(workspace.history.len(), 1);

    // ? opens contextual help and does not pop the view; it omits wrong-context keys.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('?')));
    assert!(workspace.help.is_open());
    let help = workspace_text(&mut workspace, 80, 24);
    assert!(help.contains("Help · Session overview"), "{help}");
    let lines = workspace
        .help
        .lines()
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lines.contains("Read agent reply"), "{lines}");
    assert!(lines.contains("Manage reply access"), "{lines}");
    assert!(lines.contains("Session changes"), "{lines}");
    assert!(lines.contains("Session activity"), "{lines}");
    assert!(!lines.contains("Recorded failures"), "{lines}");
    assert!(!lines.contains("Draft task from review"), "{lines}");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert_eq!(workspace.history.len(), 1);

    // a opens the permission modal; Tab moves controls and Esc closes one layer.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(workspace.assistant_access.is_open());
    let modal = workspace_text(&mut workspace, 80, 24);
    assert!(modal.contains("Agent reply access"), "{modal}");
    assert!(modal.contains("Enter approve"), "{modal}");
    // q is owned by the modal and explains rather than quitting.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('q')));
    let modal = workspace_text(&mut workspace, 80, 24);
    assert!(modal.contains("Permission modal owns keys"), "{modal}");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.assistant_access.is_open());
    assert_eq!(workspace.history.len(), 1);

    // Enter approves when focused; Tab moves to Cancel and Enter closes only.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(!workspace.assistant_access.is_open());
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::SetAssistantReplyGrant {
            source_id,
            grant: true,
        })) if source_id == "harness.opencode.ux34"
    ));
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
        "Agent reply access approved for this exact source".into(),
    ))));

    // c opens Changes and s opens Activity from the session context.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('c')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, SessionView::Changes),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Changes",
    ]))));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('s')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, SessionView::Activity),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Activity",
    ]))));
    // Esc pops the top layer; q then quits from the root.
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(press(&mut workspace, &sender, KeyCode::Char('q')));
}

#[test]
fn review_uses_primary_contract_and_contextual_availability() {
    let mut workspace = workspace_with_row();
    let row = session("harness.opencode.ux34", "ses-ux34", "completed", None);
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(row, SessionView::Review),
        review_context_page(),
    ));
    let (sender, requests) = mpsc::channel();

    // Space marks reviewed; r/a explain where they live; no silent no-op.
    assert!(!press(&mut workspace, &sender, KeyCode::Char(' ')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::MarkReviewed(ref row)) if row.session_id == "ses-ux34"
    ));
    workspace.finish(Ok(WorkspaceResponse::ReviewSaved));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Review saved"))
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Overview"))
    );
    assert!(requests.try_recv().is_err());
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("Overview"))
    );

    // Review controls still cycle with Tab and activate with Enter; Esc clears
    // the control layer before the view layer.
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert_eq!(
        workspace.history.last().unwrap().page.review_control,
        Some(0)
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Tab));
    assert_eq!(
        workspace.history.last().unwrap().page.review_control,
        Some(1)
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(
        workspace
            .history
            .last()
            .unwrap()
            .page
            .review_control
            .is_none()
    );
    assert_eq!(workspace.history.len(), 1);

    // c opens Changes, s opens Activity; ? help lists review controls and omits
    // the roster's failure filter.
    assert!(!press(&mut workspace, &sender, KeyCode::Char('c')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, SessionView::Changes),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Changes",
    ]))));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('s')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::History {
            selection: HistorySelection::Session(_, SessionView::Activity),
            ..
        })
    ));
    workspace.finish(Ok(WorkspaceResponse::History(session_history_page(&[
        "Activity",
    ]))));
    workspace.history.clear();
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(
            session("harness.opencode.ux34", "ses-ux34", "completed", None),
            SessionView::Review,
        ),
        review_context_page(),
    ));
    assert!(!press(&mut workspace, &sender, KeyCode::Char('?')));
    let lines = workspace
        .help
        .lines()
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(lines.contains("Review controls"), "{lines}");
    assert!(lines.contains("Session changes"), "{lines}");
    assert!(lines.contains("Session activity"), "{lines}");
    assert!(!lines.contains("Recorded failures"), "{lines}");
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.help.is_open());
    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(workspace.history.is_empty());
    assert!(press(&mut workspace, &sender, KeyCode::Char('q')));
}

#[test]
fn reply_and_access_availability_follow_live_state() {
    // No reply: r is unavailable in palette/help and emits an explanation.
    let mut workspace = overview_workspace(None, false);
    let (sender, _requests) = mpsc::channel();
    let entries = workspace.palette_entries();
    let reply = entries
        .iter()
        .find(|entry| entry.key == keymap::id::REPLY)
        .expect("overview palette carries reply action");
    assert!(
        !reply.enabled,
        "reply must be disabled without a visible reply"
    );
    assert!(reply.detail.contains("reply"), "{}", reply.detail);
    assert!(!press(&mut workspace, &sender, KeyCode::Char('r')));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("reply"))
    );
    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(
        workspace
            .message
            .as_deref()
            .is_some_and(|message| message.contains("access"))
    );

    // Permission-required reply explains the access route.
    let mut denied = overview_workspace(Some(conversation_access()), false);
    assert!(!press(&mut denied, &sender, KeyCode::Char('r')));
    assert!(
        denied
            .message
            .as_deref()
            .is_some_and(|message| message.contains("manage reply access")),
        "{:?}",
        denied.message
    );
    let entries = denied.palette_entries();
    assert!(
        entries
            .iter()
            .any(|entry| entry.key == keymap::id::MANAGE_REPLY_ACCESS && entry.enabled)
    );
}

fn fixture_for(context: keymap::Context) -> Workspace {
    let row = session("harness.opencode.ux34", "ses-ux34", "completed", None);
    match context {
        keymap::Context::CommandCenter => workspace_with_row(),
        keymap::Context::Overview => overview_workspace(Some(conversation_access()), false),
        keymap::Context::Review => {
            let mut workspace = workspace_with_row();
            workspace.history.push(HistoryView::new(
                HistorySelection::Session(row, SessionView::Review),
                review_context_page(),
            ));
            workspace
        }
        keymap::Context::Activity
        | keymap::Context::Changes
        | keymap::Context::Evidence
        | keymap::Context::Prompts => {
            let mut workspace = workspace_with_row();
            let (view, title) = match context {
                keymap::Context::Activity => (SessionView::Activity, "Activity"),
                keymap::Context::Changes => (SessionView::Changes, "Changes"),
                _ => (SessionView::Details, "Session details"),
            };
            workspace.history.push(HistoryView::new(
                HistorySelection::Session(row, view),
                session_history_page(&[title]),
            ));
            workspace
        }
        _ => workspace_with_row(),
    }
}

fn event_for(binding: &keymap::Binding) -> event::KeyEvent {
    match binding.key {
        keymap::KeyPattern::Plain(code) => key(code),
        keymap::KeyPattern::Ctrl(ch) => {
            event::KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
        }
        keymap::KeyPattern::Alt(code) => event::KeyEvent::new(code, KeyModifiers::ALT),
    }
}

#[test]
fn unavailable_advertised_keys_explain_themselves_in_each_primary_context() {
    for context in [
        keymap::Context::CommandCenter,
        keymap::Context::Overview,
        keymap::Context::Review,
        keymap::Context::Activity,
        keymap::Context::Changes,
        keymap::Context::Evidence,
    ] {
        for action in keymap::actions(context) {
            if matches!(
                action.id,
                keymap::id::MOVE
                    | keymap::id::BACK
                    | keymap::id::INSPECT
                    | keymap::id::SEARCH
                    | keymap::id::QUIT
                    | keymap::id::THEMES
                    | keymap::id::HELP
                    | keymap::id::PALETTE
                    | keymap::id::INSPECTOR_SECTIONS
                    | keymap::id::REVIEW_CONTROLS
                    | keymap::id::FAMILY
            ) {
                continue;
            }
            let Some(binding) = action.bindings.iter().find(|binding| binding.advertised) else {
                continue;
            };
            let mut workspace = fixture_for(context);
            let Some(reason) = workspace.action_unavailable(action.id) else {
                continue;
            };
            assert!(
                !reason.is_empty(),
                "{} has an empty unavailable reason",
                action.id
            );
            let event = event_for(binding);
            let quit = workspace.key(&mpsc::channel().0, event);
            assert!(!quit, "unavailable {} quit the cockpit", action.id);
            assert_eq!(
                workspace.message.as_deref(),
                Some(reason),
                "{context:?} {} key {:?} did not explain its unavailability",
                action.id,
                binding.label
            );
            assert!(!workspace.help.is_open());
            assert!(!workspace.palette.is_open());
            assert!(!workspace.assistant_access.is_open());
        }
    }
}
