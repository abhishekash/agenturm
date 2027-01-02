//! Focused PR #739 repair wiring tests for revocation and lifecycle state.

use super::tests::{press, session, session_history_page, workspace_text};
use super::*;
use crate::workbench::{
    ConversationAccess, ConversationPage, ConversationPart, ConversationPartKind,
    ConversationPartState, PromptKind, ReplyEntry, ReplyFinality,
};
use std::sync::atomic::AtomicBool;

fn access(granted: bool, can_grant: bool) -> ConversationAccess {
    ConversationAccess {
        source_id: "harness.opencode.review".into(),
        content_kind: "opencode.assistant_text".into(),
        source_label: "OpenCode".into(),
        permits: "Shows visible agent answer text from this exact local source only. Prompts remain separate; no reasoning or tool output; read-only local source.".into(),
        revoke_hint: "agenturm content revoke --kind opencode.assistant_text --source-id harness.opencode.review --config <sources.json> --db <history.sqlite>".into(),
        grant_hint: if can_grant {
            "agenturm content grant --kind opencode.assistant_text --source-id harness.opencode.review --config <sources.json> --db <history.sqlite>".into()
        } else {
            String::new()
        },
        can_grant,
        granted,
    }
}

fn part(
    kind: ConversationPartKind,
    event: &str,
    text: Option<&str>,
    state: ConversationPartState,
    finality: Option<ReplyFinality>,
) -> ConversationPart {
    ConversationPart {
        kind,
        event_id: event.into(),
        revision: 0,
        turn_id: "turn-1".into(),
        timestamp: 100,
        finality,
        excerpt: text.map(str::to_owned),
        state,
    }
}

fn page(
    generation: u64,
    access: Option<ConversationAccess>,
    reply: Option<ConversationPart>,
) -> ConversationPage {
    let reply_entry = reply.as_ref().and_then(|reply| {
        (reply.state == ConversationPartState::Available).then(|| ReplyEntry {
            anchor: WorkAnchor {
                source: "harness.opencode.review".into(),
                session: "ses-review".into(),
                worker: None,
                turn: Some("turn-1".into()),
            },
            event_id: reply.event_id.clone(),
            revision: 0,
            timestamp: reply.timestamp,
            snapshot_id: Some(9.into()),
            history_identity: None,
            finality: reply.finality.unwrap_or(ReplyFinality::Complete),
        })
    });
    ConversationPage {
        anchor: WorkAnchor {
            source: "harness.opencode.review".into(),
            session: "ses-review".into(),
            worker: None,
            turn: None,
        },
        snapshot_id: 9.into(),
        request_generation: generation,
        history_identity: None,
        access,
        request: Some(part(
            ConversationPartKind::Request,
            "request-1",
            Some("Review the checkout retry path for dropped refunds."),
            ConversationPartState::Available,
            None,
        )),
        latest_instruction: None,
        pending_question: None,
        reply,
        reply_entry,
        truncated: false,
        notice: None,
    }
}

fn overview_workspace() -> Workspace {
    let row = session("harness.opencode.review", "ses-review", "completed", None);
    let mut history = session_history_page(&["Session overview"]);
    history.snapshot.history_snapshot_id = 9.into();
    let mut workspace = Workspace::new();
    workspace
        .agents
        .update(super::tests::catalog(vec![row.clone()]));
    workspace.history.push(HistoryView::new(
        HistorySelection::Session(row, SessionView::Overview),
        history,
    ));
    workspace
}

fn authorize(workspace: &mut Workspace, page: ConversationPage) {
    workspace.conversation_pending = Some(page.request_generation);
    assert!(workspace.accept_conversation_page(page));
}

#[test]
fn fresh_denied_reply_read_clears_cached_overview_excerpt_immediately() {
    let mut workspace = overview_workspace();
    let (sender, requests) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(true, false)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("PRIVATE_REPLY_BODY"),
                ConversationPartState::Available,
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    assert!(workspace_text(&mut workspace, 80, 24).contains("PRIVATE_REPLY_BODY"));
    press(&mut workspace, &sender, KeyCode::Char('r'));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::RevealReply(..)))
    ));
    workspace.finish(Err(
        "The selected assistant reply preview requires approval for the current source".into(),
    ));
    assert!(workspace.conversation.is_none());
    assert!(workspace.conversation_key.is_none());
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(!text.contains("PRIVATE_REPLY_BODY"), "{text}");
}

#[test]
fn accepted_permission_loss_clears_open_reader_and_old_excerpt() {
    let mut workspace = overview_workspace();
    let (sender, requests) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(true, false)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("PRIVATE_OLD_REPLY"),
                ConversationPartState::Available,
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    press(&mut workspace, &sender, KeyCode::Char('r'));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(WorkCommand::RevealReply(..)))
    ));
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
        .send(serde_json::to_vec("PRIVATE_OPEN_READER_BODY").unwrap())
        .unwrap();
    workspace.prompt_receiver = Some(receiver);
    assert!(workspace.poll_prompt_delivery());
    assert!(workspace.prompt.is_some());
    assert!(workspace.pending_reply.is_some());

    // A refreshed page reports the revoked grant and no verified excerpt.
    let mut denied = page(
        77,
        Some(access(false, true)),
        Some(part(
            ConversationPartKind::Reply,
            "reply-1",
            None,
            ConversationPartState::PermissionRequired(
                "Agent reply needs separate content approval for this source".into(),
            ),
            Some(ReplyFinality::Complete),
        )),
    );
    denied.snapshot_id = 9.into();
    workspace.conversation_pending = Some(77);
    workspace.pending = None;
    assert!(workspace.accept_conversation_page(denied));
    assert!(workspace.prompt.is_none());
    assert!(workspace.pending_reply.is_none());
    assert!(!workspace.assistant_access.is_open());
    let text = workspace_text(&mut workspace, 80, 24);
    assert!(!text.contains("PRIVATE_OLD_REPLY"), "{text}");
    assert!(!text.contains("PRIVATE_OPEN_READER_BODY"), "{text}");
    assert!(
        text.contains("checkout retry path"),
        "prompt stays visible after reply revocation: {text}"
    );
    assert!(
        text.contains("Agent reply hidden · a Enable replies"),
        "{text}"
    );
    assert!(
        !text.contains("harness.opencode.review")
            && !text.contains("opencode.assistant_text")
            && !text.contains("agenturm content")
            && !text.contains("separate content approval"),
        "revoked permission notice must stay concise and leak-free: {text}"
    );
}

#[test]
fn first_use_review_keeps_details_in_confirmation_modal_and_cancels_safely() {
    let mut workspace = overview_workspace();
    let (sender, requests) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(false, true)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("PRIVATE_REPLY_CANARY"),
                ConversationPartState::PermissionRequired(
                    "Agent reply needs separate content approval for this source".into(),
                ),
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    for (width, height) in [(80u16, 24u16), (60, 18)] {
        let text = workspace_text(&mut workspace, width, height);
        assert!(
            text.contains("checkout retry path"),
            "{width}x{height}: prompt stays readable without reply access: {text}"
        );
        assert!(
            text.contains("Agent reply hidden · a Enable replies"),
            "{width}x{height}: {text}"
        );
        for forbidden in [
            "harness.opencode.review",
            "opencode.assistant_text",
            "agenturm content",
            "--source-id",
            "separate content approval",
            "PRIVATE_REPLY_CANARY",
        ] {
            assert!(
                !text.contains(forbidden),
                "{width}x{height}: leaked {forbidden:?}: {text}"
            );
        }
    }

    assert!(!press(&mut workspace, &sender, KeyCode::Char('a')));
    assert!(workspace.assistant_access.is_open());
    assert!(requests.try_recv().is_err());
    for (width, height) in [(80u16, 24u16), (60, 18)] {
        let modal = workspace_text(&mut workspace, width, height);
        let flat = modal
            .replace(['│', '┌', '┐', '└', '┘', '─', '"'], " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            flat.contains("Source: OpenCode · harness.opencode.review"),
            "{width}x{height}: {modal}"
        );
        assert!(
            flat.contains("Kind: opencode.assistant_text"),
            "{width}x{height}: {modal}"
        );
        assert!(
            flat.contains(
                "Permits: Shows visible agent answer text from this exact local source only"
            ),
            "{width}x{height}: {modal}"
        );
        assert!(
            flat.contains(
                "Revoke: agenturm content revoke --kind opencode.assistant_text --source-id harness.opencode.review --config <sources.json> --db <history.sqlite>"
            ),
            "{width}x{height}: {modal}"
        );
        assert!(
            flat.contains(
                "Grant: agenturm content grant --kind opencode.assistant_text --source-id harness.opencode.review --config <sources.json> --db <history.sqlite>"
            ),
            "{width}x{height}: {modal}"
        );
        assert!(
            flat.contains("Enter approve · Esc cancel"),
            "{width}x{height}: {modal}"
        );
        assert!(!modal.contains("PRIVATE_REPLY_CANARY"), "{modal}");
    }

    assert!(!press(&mut workspace, &sender, KeyCode::Esc));
    assert!(!workspace.assistant_access.is_open());
    assert!(requests.try_recv().is_err());
    assert!(workspace.conversation.is_some());
    let cancelled = workspace_text(&mut workspace, 80, 24);
    assert!(cancelled.contains("Agent reply hidden · a Enable replies"));
    assert!(!cancelled.contains("harness.opencode.review"));
    assert!(!cancelled.contains("PRIVATE_REPLY_CANARY"));
}

#[test]
fn approve_and_revoke_wire_the_exact_source_scope_and_clear_the_reply() {
    let mut workspace = overview_workspace();
    let (sender, requests) = mpsc::channel();
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(false, true)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                None,
                ConversationPartState::PermissionRequired(
                    "Agent reply needs separate content approval for this source".into(),
                ),
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    press(&mut workspace, &sender, KeyCode::Char('a'));
    assert!(workspace.assistant_access.is_open());
    assert!(!press(&mut workspace, &sender, KeyCode::Enter));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(
            WorkCommand::SetAssistantReplyGrant { source_id, grant: true }
        )) if source_id == "harness.opencode.review"
    ));
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
        "Agent reply access approved for this exact source".into(),
    ))));

    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(true, false)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("VISIBLE_REPLY_BODY"),
                ConversationPartState::Available,
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    let granted = workspace_text(&mut workspace, 80, 24);
    assert!(granted.contains("VISIBLE_REPLY_BODY"), "{granted}");
    assert!(granted.contains("a inspect or revoke"), "{granted}");
    assert!(!granted.contains("harness.opencode.review"), "{granted}");

    press(&mut workspace, &sender, KeyCode::Char('a'));
    let modal = workspace_text(&mut workspace, 60, 18);
    assert!(modal.contains("x revoke · Esc cancel"), "{modal}");
    assert!(!press(&mut workspace, &sender, KeyCode::Char('x')));
    assert!(matches!(
        requests.try_recv(),
        Ok(WorkspaceRequest::Work(
            WorkCommand::SetAssistantReplyGrant { source_id, grant: false }
        )) if source_id == "harness.opencode.review"
    ));
    workspace.finish(Ok(WorkspaceResponse::Work(WorkResult::Status(
        "Agent reply access revoked for this exact source".into(),
    ))));
    assert!(workspace.maybe_request_conversation(&sender));
    let generation = workspace.conversation_generation;
    let _ = requests.try_recv();
    authorize(
        &mut workspace,
        page(
            generation,
            Some(access(false, true)),
            Some(part(
                ConversationPartKind::Reply,
                "reply-1",
                None,
                ConversationPartState::PermissionRequired(
                    "Agent reply needs separate content approval for this source".into(),
                ),
                Some(ReplyFinality::Complete),
            )),
        ),
    );
    let revoked = workspace_text(&mut workspace, 80, 24);
    assert!(!revoked.contains("VISIBLE_REPLY_BODY"), "{revoked}");
    assert!(
        revoked.contains("Agent reply hidden · a Enable replies"),
        "{revoked}"
    );
    assert!(!revoked.contains("harness.opencode.review"), "{revoked}");
    assert!(!revoked.contains("agenturm content"), "{revoked}");
}

#[test]
fn completed_unanswered_request_is_not_waiting_but_active_lifecycle_is() {
    let row = session("harness.opencode.review", "ses-review", "completed", None);
    let request = part(
        ConversationPartKind::PendingQuestion,
        "request-1",
        Some("Check the settlement ledger."),
        ConversationPartState::Available,
        None,
    );
    let mut conversation = page(1, Some(access(true, false)), None);
    conversation.request = None;
    conversation.pending_question = Some(request);
    let observation = |state: &str, at: u64| agenturm_kernel::Observation {
        harness_id: ExtensionId::parse("harness.opencode.review").unwrap(),
        event_id: format!("lifecycle-{state}"),
        revision: 0,
        identity: agenturm_kernel::ObservationIdentity {
            scope: agenturm_kernel::ObservationScope::Session,
            session_id: Some("ses-review".into()),
            worker_id: None,
            turn_id: Some("turn-1".into()),
            operation_id: None,
        },
        observed_at_unix_ns: at,
        kind: ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: None,
        },
    };
    // The base helper produces a fresh page each call; attach the lifecycle.
    let mut completed_page = session_history_page(&["Session overview"]);
    completed_page
        .snapshot
        .observations
        .push(observation("completed", 200));
    let completed = HistoryView::new(
        HistorySelection::Session(row.clone(), SessionView::Overview),
        completed_page,
    );
    assert_eq!(
        pending_reply_display(&completed, &conversation),
        PendingReplyDisplay::NoReplyCaptured
    );
    let (rows, _) = compose_conversation_rows(
        &conversation,
        pending_reply_display(&completed, &conversation),
    );
    let rendered = rows
        .iter()
        .map(|row| format!("{}  {}", row.label, row.value))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("No reply captured"), "{rendered}");
    assert!(!rendered.contains("Waiting for a reply"), "{rendered}");

    let mut active_page = session_history_page(&["Session overview"]);
    active_page
        .snapshot
        .observations
        .push(observation("running", 200));
    let active = HistoryView::new(
        HistorySelection::Session(row, SessionView::Overview),
        active_page,
    );
    assert_eq!(
        pending_reply_display(&active, &conversation),
        PendingReplyDisplay::Waiting
    );
}

#[test]
fn long_reply_truncation_notice_is_rendered_and_reader_stays_available() {
    let notice = "[Truncated excerpt: first 8.0 KiB of 9.6 KiB; preview limit 8 KiB, source limit 16 KiB. Open Work log for the recorded source record.]\n\nReviewed the payment retry path.";
    let mut conversation = page(
        1,
        Some(access(true, false)),
        Some(part(
            ConversationPartKind::Reply,
            "reply-long",
            Some(notice),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        )),
    );
    conversation.request = None;
    let (rows, reply_available) =
        compose_conversation_rows(&conversation, PendingReplyDisplay::NoReplyCaptured);
    assert!(reply_available);
    let rendered = rows
        .iter()
        .map(|row| format!("{}  {}", row.label, row.value))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Truncated excerpt"), "{rendered}");
    assert!(rendered.contains("16 KiB"), "{rendered}");
}
