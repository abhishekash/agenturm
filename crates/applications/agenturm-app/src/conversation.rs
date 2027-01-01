//! Pure conversation projection over typed message references.
//!
//! This module never reads sources or bodies. It selects the request,
//! latest instruction and latest matching visible reply for one exact
//! source/session/worker/turn scope. Scope equality includes every identity
//! component, so identical event/turn IDs in another source or worker never
//! collide. A truncated metadata page never claims to contain the original
//! request.

use agenturm_kernel::ExtensionId;

/// Exact conversation owner scope. `turn_id: None` selects the newest turn
/// that has a user request in this exact source/session/worker scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationScope {
    pub(crate) source_id: ExtensionId,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: Option<String>,
}

/// One typed user or assistant message reference. No body is carried.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationMessageRef {
    pub(crate) source_id: ExtensionId,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: String,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) observed_at_unix_ns: u64,
}

/// Explicit assistant reply finality. Unknown completion is always `Latest`
/// and never promoted to `Complete`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplyFinality {
    Complete,
    Latest,
}

/// Whether an assistant reference is a visible answer or an excluded
/// fragment/progress row.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplyVisibility {
    Visible,
    PartialFragment,
    Hidden,
}

/// One assistant reply candidate. `in_reply_to` optionally pins the exact
/// instruction/stage it answers; a mismatch is a sibling and is excluded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationReplyRef {
    pub(crate) message: ConversationMessageRef,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) visibility: ReplyVisibility,
    pub(crate) finality: Option<ReplyFinality>,
}

/// Bounded typed references supplied to the pure selector.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConversationReferences {
    pub(crate) requests: Vec<ConversationMessageRef>,
    pub(crate) replies: Vec<ConversationReplyRef>,
    pub(crate) requests_truncated: bool,
    pub(crate) replies_truncated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConversationCoverage {
    Complete,
    Partial,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationSelection {
    pub(crate) scope: ConversationScope,
    pub(crate) turn_id: Option<String>,
    pub(crate) coverage: ConversationCoverage,
    pub(crate) truncated: bool,
    pub(crate) original_request: Option<ConversationMessageRef>,
    pub(crate) latest_instruction: Option<ConversationMessageRef>,
    pub(crate) latest_instruction_is_distinct: bool,
    pub(crate) pending_question: Option<ConversationMessageRef>,
    pub(crate) reply: Option<ConversationReplyRef>,
    pub(crate) reply_finality: Option<ReplyFinality>,
}

fn in_scope(message: &ConversationMessageRef, scope: &ConversationScope) -> bool {
    message.source_id == scope.source_id
        && message.session_id == scope.session_id
        && message.worker_id == scope.worker_id
        && !message.turn_id.is_empty()
        && !message.event_id.is_empty()
}

/// Deterministic total order. Timestamps are primary; user messages sort
/// before assistant replies at the same timestamp; revision and event ID break
/// any remaining tie without depending on input order.
fn message_order(message: &ConversationMessageRef, assistant: bool) -> (u64, u8, u32, &str) {
    (
        message.observed_at_unix_ns,
        u8::from(assistant),
        message.revision,
        message.event_id.as_str(),
    )
}

fn same_message(left: &ConversationMessageRef, right: &ConversationMessageRef) -> bool {
    left.source_id == right.source_id
        && left.session_id == right.session_id
        && left.worker_id == right.worker_id
        && left.turn_id == right.turn_id
        && left.event_id == right.event_id
        && left.revision == right.revision
}

/// Pure selector for one exact scope. See module documentation for ordering,
/// completion and truncation rules.
pub(crate) fn select_conversation(
    scope: &ConversationScope,
    references: &ConversationReferences,
) -> ConversationSelection {
    let mut requests: Vec<&ConversationMessageRef> = references
        .requests
        .iter()
        .filter(|message| in_scope(message, scope))
        .filter(|message| {
            scope
                .turn_id
                .as_deref()
                .is_none_or(|turn| message.turn_id == turn)
        })
        .collect();
    let resolved_turn = scope.turn_id.clone().or_else(|| {
        requests
            .iter()
            .max_by_key(|message| message_order(message, false))
            .map(|message| message.turn_id.clone())
    });
    if let Some(turn) = resolved_turn.as_deref() {
        requests.retain(|message| message.turn_id == turn);
    } else {
        requests.clear();
    }
    requests.sort_by_key(|message| message_order(message, false));
    requests.dedup_by(|left, right| same_message(left, right));

    let truncated = references.requests_truncated || references.replies_truncated;
    let coverage = if truncated {
        ConversationCoverage::Partial
    } else {
        ConversationCoverage::Complete
    };
    let original_request = if references.requests_truncated {
        None
    } else {
        requests.first().map(|message| (*message).clone())
    };
    let latest_request = requests.last().map(|message| (*message).clone());
    let latest_instruction = match (&original_request, &latest_request) {
        (Some(original), Some(latest)) if !same_message(original, latest) => Some(latest.clone()),
        (None, None) => None,
        // When request coverage is truncated the original request is unknown;
        // do not double-claim the newest row as a distinct instruction.
        (None, Some(_)) => None,
        _ => None,
    };
    let latest_instruction_is_distinct = latest_instruction.is_some();

    let reply = latest_request.as_ref().and_then(|instruction| {
        let instruction_order = message_order(instruction, false);
        references
            .replies
            .iter()
            .filter(|reply| in_scope(&reply.message, scope))
            .filter(|reply| resolved_turn.as_deref() == Some(reply.message.turn_id.as_str()))
            .filter(|reply| reply.visibility == ReplyVisibility::Visible)
            .filter(|reply| message_order(&reply.message, true) > instruction_order)
            .filter(|reply| {
                reply
                    .in_reply_to
                    .as_deref()
                    .is_none_or(|target| target == instruction.event_id)
            })
            .max_by_key(|reply| message_order(&reply.message, true))
            .cloned()
    });
    let reply_finality = reply.as_ref().map(|reply| match reply.finality {
        Some(ReplyFinality::Complete) => ReplyFinality::Complete,
        Some(ReplyFinality::Latest) | None => ReplyFinality::Latest,
    });
    let pending_question = if reply.is_none() {
        latest_request
    } else {
        None
    };

    ConversationSelection {
        scope: scope.clone(),
        turn_id: resolved_turn,
        coverage,
        truncated,
        original_request,
        latest_instruction,
        latest_instruction_is_distinct,
        pending_question,
        reply,
        reply_finality,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str) -> ExtensionId {
        ExtensionId::parse(id).unwrap()
    }

    fn message(
        source_id: &str,
        session: &str,
        worker: Option<&str>,
        turn: &str,
        event: &str,
        timestamp: u64,
    ) -> ConversationMessageRef {
        ConversationMessageRef {
            source_id: source(source_id),
            session_id: session.into(),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.into(),
            event_id: event.into(),
            revision: 0,
            observed_at_unix_ns: timestamp,
        }
    }

    fn reply(
        message: ConversationMessageRef,
        in_reply_to: Option<&str>,
        visibility: ReplyVisibility,
        finality: Option<ReplyFinality>,
    ) -> ConversationReplyRef {
        ConversationReplyRef {
            message,
            in_reply_to: in_reply_to.map(str::to_owned),
            visibility,
            finality,
        }
    }

    #[test]
    fn completed_turn_selects_original_latest_instruction_and_visible_reply() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: Some("turn-1".into()),
        };
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-1", "u2", 30),
            ],
            replies: vec![
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a1", 20),
                    Some("u1"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a2", 40),
                    Some("u2"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a3", 50),
                    Some("u2"),
                    ReplyVisibility::PartialFragment,
                    None,
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a4", 60),
                    Some("u1"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(selected.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert!(selected.latest_instruction_is_distinct);
        assert_eq!(selected.reply.as_ref().unwrap().message.event_id, "a2");
        assert_eq!(selected.reply_finality, Some(ReplyFinality::Complete));
        assert!(selected.pending_question.is_none());
        assert_eq!(selected.coverage, ConversationCoverage::Complete);
    }

    #[test]
    fn unknown_finality_is_latest_and_never_complete() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: Some("turn-1".into()),
        };
        let references = ConversationReferences {
            requests: vec![message(
                "harness.opencode",
                "session",
                None,
                "turn-1",
                "u1",
                10,
            )],
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-1", "a1", 20),
                None,
                ReplyVisibility::Visible,
                None,
            )],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.reply.as_ref().unwrap().message.event_id, "a1");
        assert_eq!(selected.reply_finality, Some(ReplyFinality::Latest));
        assert!(selected.latest_instruction.is_none());
    }

    #[test]
    fn pending_third_turn_never_pairs_new_request_with_old_reply() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: None,
        };
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-2", "u2", 30),
                message("harness.opencode", "session", None, "turn-3", "u3", 50),
            ],
            replies: vec![
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a1", 20),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-2", "a2", 40),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.turn_id.as_deref(), Some("turn-3"));
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u3");
        assert!(selected.latest_instruction.is_none());
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u3");
        assert!(selected.reply.is_none());
        assert_eq!(selected.reply_finality, None);

        // Even when selecting the completed turn explicitly, only that turn's
        // reply is returned.
        let completed = select_conversation(
            &ConversationScope {
                turn_id: Some("turn-2".into()),
                ..scope
            },
            &references,
        );
        assert_eq!(completed.original_request.as_ref().unwrap().event_id, "u2");
        assert_eq!(completed.reply.as_ref().unwrap().message.event_id, "a2");
    }

    #[test]
    fn pending_newer_instruction_in_same_turn_invalidates_prior_reply() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: Some("turn-1".into()),
        };
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-1", "u2", 30),
            ],
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-1", "a1", 20),
                Some("u1"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(selected.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert!(selected.reply.is_none());
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u2");
        assert_eq!(selected.reply_finality, None);
    }

    #[test]
    fn truncated_page_cannot_claim_original_request() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: Some("turn-1".into()),
        };
        let references = ConversationReferences {
            requests: vec![message(
                "harness.opencode",
                "session",
                None,
                "turn-1",
                "u-later",
                30,
            )],
            requests_truncated: true,
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-1", "a1", 40),
                None,
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert!(selected.truncated);
        assert_eq!(selected.coverage, ConversationCoverage::Partial);
        assert!(selected.original_request.is_none());
        assert!(selected.latest_instruction.is_none());
        assert_eq!(selected.pending_question, None);
        assert_eq!(selected.reply.as_ref().unwrap().message.event_id, "a1");
    }

    #[test]
    fn identical_ids_across_workers_and_sources_never_collide() {
        let references = ConversationReferences {
            requests: vec![
                message("harness.a", "shared", Some("worker-a"), "turn-1", "u1", 10),
                message("harness.a", "shared", Some("worker-b"), "turn-1", "u1", 10),
                message("harness.b", "shared", Some("worker-a"), "turn-1", "u1", 10),
            ],
            replies: vec![
                reply(
                    message("harness.a", "shared", Some("worker-a"), "turn-1", "a1", 20),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.a", "shared", Some("worker-b"), "turn-1", "a1", 20),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Latest),
                ),
                reply(
                    message("harness.b", "shared", Some("worker-a"), "turn-1", "a1", 20),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let worker_b = select_conversation(
            &ConversationScope {
                source_id: source("harness.a"),
                session_id: "shared".into(),
                worker_id: Some("worker-b".into()),
                turn_id: Some("turn-1".into()),
            },
            &references,
        );
        assert_eq!(
            worker_b
                .original_request
                .as_ref()
                .unwrap()
                .worker_id
                .as_deref(),
            Some("worker-b")
        );
        assert_eq!(worker_b.reply_finality, Some(ReplyFinality::Latest));

        let main_scope = select_conversation(
            &ConversationScope {
                source_id: source("harness.a"),
                session_id: "shared".into(),
                worker_id: None,
                turn_id: Some("turn-1".into()),
            },
            &references,
        );
        assert!(main_scope.original_request.is_none());
        assert!(main_scope.reply.is_none());

        let source_b = select_conversation(
            &ConversationScope {
                source_id: source("harness.b"),
                session_id: "shared".into(),
                worker_id: Some("worker-a".into()),
                turn_id: Some("turn-1".into()),
            },
            &references,
        );
        assert_eq!(
            source_b
                .original_request
                .as_ref()
                .unwrap()
                .source_id
                .as_str(),
            "harness.b"
        );
        assert_eq!(source_b.reply_finality, Some(ReplyFinality::Complete));
    }

    #[test]
    fn sibling_hidden_and_partial_replies_are_excluded() {
        let scope = ConversationScope {
            source_id: source("harness.opencode"),
            session_id: "session".into(),
            worker_id: None,
            turn_id: Some("turn-1".into()),
        };
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-1", "u2", 20),
            ],
            replies: vec![
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a1", 30),
                    Some("u1"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a2", 40),
                    Some("u3"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a3", 50),
                    Some("u2"),
                    ReplyVisibility::Hidden,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a4", 60),
                    Some("u2"),
                    ReplyVisibility::PartialFragment,
                    None,
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert!(selected.reply.is_none());
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u2");
    }
}
