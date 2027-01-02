//! Pure conversation projection over typed message references.
//!
//! This module never reads sources or bodies. For one exact
//! source/session/worker scope it keeps the earliest proven assignment and the
//! latest turn separately: `original_request` is the earliest request in scope
//! (or in the explicitly inspected turn), while replies are paired only to the
//! newest request of the resolved turn. Scope equality includes every identity
//! component, so identical event/turn IDs in another source or worker never
//! collide. A truncated metadata page never claims to contain the original
//! request, and truncated reply metadata never proves a request unanswered.

use agenturm_kernel::ExtensionId;

/// Exact conversation owner scope. `turn_id: None` covers the whole
/// source/session/worker conversation: the earliest request across scope is
/// the assignment and the newest request selects the latest turn for reply
/// pairing. `Some` restricts inspection to exactly that turn.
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

/// Why `reply` is absent for the resolved latest request. This is a pure
/// metadata fact; it never proves the agent is still running.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplyAbsence {
    /// A visible reply was selected, or no latest request exists in scope.
    None,
    /// The latest request has no matching visible reply and reply metadata is
    /// complete. `pending_question` names that request. Callers combine this
    /// with run lifecycle before messaging: active evidence may mean waiting,
    /// while a completed run must report that no reply was captured.
    UnansweredRequest,
    /// Reply metadata was truncated, so a missing reply cannot be claimed as
    /// unanswered or waiting.
    ReplyUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationSelection {
    pub(crate) scope: ConversationScope,
    /// Latest turn containing a request (or the explicitly inspected turn).
    pub(crate) turn_id: Option<String>,
    pub(crate) coverage: ConversationCoverage,
    pub(crate) truncated: bool,
    /// Earliest request in scope (or in the explicit turn). `None` when request
    /// metadata is truncated because the true original cannot be proven.
    pub(crate) original_request: Option<ConversationMessageRef>,
    /// Newest request in the resolved turn.
    pub(crate) latest_request: Option<ConversationMessageRef>,
    /// Newest request when it is distinct from `original_request`. `None` when
    /// request metadata is truncated because distinctness cannot be proven.
    pub(crate) latest_instruction: Option<ConversationMessageRef>,
    pub(crate) latest_instruction_is_distinct: bool,
    /// Latest request when it is proven unanswered in complete reply metadata.
    /// This does not by itself mean the run is still waiting.
    pub(crate) pending_question: Option<ConversationMessageRef>,
    pub(crate) reply: Option<ConversationReplyRef>,
    pub(crate) reply_finality: Option<ReplyFinality>,
    pub(crate) reply_absence: ReplyAbsence,
}

fn in_scope(message: &ConversationMessageRef, scope: &ConversationScope) -> bool {
    message.source_id == scope.source_id
        && message.session_id == scope.session_id
        && message.worker_id == scope.worker_id
        && !message.turn_id.is_empty()
        && !message.event_id.is_empty()
}

/// Deterministic total order. Timestamps are primary; user messages sort
/// before assistant replies at the same timestamp; revision, event ID and turn
/// ID break any remaining tie without depending on input order.
fn message_order(message: &ConversationMessageRef, assistant: bool) -> (u64, u8, u32, &str, &str) {
    (
        message.observed_at_unix_ns,
        u8::from(assistant),
        message.revision,
        message.event_id.as_str(),
        message.turn_id.as_str(),
    )
}

fn compare_message_order(
    left: &ConversationMessageRef,
    right: &ConversationMessageRef,
    assistant: bool,
) -> std::cmp::Ordering {
    (
        left.observed_at_unix_ns,
        u8::from(assistant),
        left.revision,
        left.event_id.as_str(),
        left.turn_id.as_str(),
    )
        .cmp(&(
            right.observed_at_unix_ns,
            u8::from(assistant),
            right.revision,
            right.event_id.as_str(),
            right.turn_id.as_str(),
        ))
}

fn same_message(left: &ConversationMessageRef, right: &ConversationMessageRef) -> bool {
    left.source_id == right.source_id
        && left.session_id == right.session_id
        && left.worker_id == right.worker_id
        && left.turn_id == right.turn_id
        && left.event_id == right.event_id
        && left.revision == right.revision
}

fn matching_replies(
    scope: &ConversationScope,
    references: &ConversationReferences,
    instruction: &ConversationMessageRef,
    turn: &str,
) -> Vec<ConversationReplyRef> {
    let instruction_order = message_order(instruction, false);
    references
        .replies
        .iter()
        .filter(|reply| in_scope(&reply.message, scope))
        .filter(|reply| reply.message.turn_id == turn)
        .filter(|reply| reply.visibility == ReplyVisibility::Visible)
        .filter(|reply| message_order(&reply.message, true) > instruction_order)
        .filter(|reply| {
            reply
                .in_reply_to
                .as_deref()
                .is_none_or(|target| target == instruction.event_id)
        })
        .cloned()
        .collect()
}

/// Authorized-reply candidates for the selected latest request, newest first.
/// Selection may probe an earlier candidate when a newer assistant row is an
/// incidental progress/tool-only step that cannot prove a visible final answer.
pub(crate) fn reply_candidates(
    selection: &ConversationSelection,
    references: &ConversationReferences,
) -> Vec<ConversationReplyRef> {
    let Some(instruction) = selection.latest_request.as_ref() else {
        return Vec::new();
    };
    let Some(turn) = selection.turn_id.as_deref() else {
        return Vec::new();
    };
    let mut replies = matching_replies(&selection.scope, references, instruction, turn);
    replies.sort_by(|left, right| compare_message_order(&left.message, &right.message, true));
    replies.reverse();
    replies
}

/// Pure selector for one exact scope. See module documentation for ordering,
/// completion and truncation rules.
pub(crate) fn select_conversation(
    scope: &ConversationScope,
    references: &ConversationReferences,
) -> ConversationSelection {
    let explicit_turn = scope.turn_id.as_deref();
    let mut scoped_requests: Vec<&ConversationMessageRef> = references
        .requests
        .iter()
        .filter(|message| in_scope(message, scope))
        .collect();
    scoped_requests.sort_by_key(|message| message_order(message, false));
    scoped_requests.dedup_by(|left, right| same_message(left, right));

    let resolved_turn = explicit_turn.map(str::to_owned).or_else(|| {
        scoped_requests
            .last()
            .map(|message| message.turn_id.clone())
    });
    let latest_turn_requests: Vec<&ConversationMessageRef> = scoped_requests
        .iter()
        .copied()
        .filter(|message| resolved_turn.as_deref() == Some(message.turn_id.as_str()))
        .collect();

    let truncated = references.requests_truncated || references.replies_truncated;
    let coverage = if truncated {
        ConversationCoverage::Partial
    } else {
        ConversationCoverage::Complete
    };
    let original_request = if references.requests_truncated {
        None
    } else if explicit_turn.is_some() {
        latest_turn_requests
            .first()
            .map(|message| (*message).clone())
    } else {
        scoped_requests.first().map(|message| (*message).clone())
    };
    let latest_request = latest_turn_requests
        .last()
        .map(|message| (*message).clone());
    let latest_instruction = match (&original_request, &latest_request) {
        (Some(original), Some(latest)) if !same_message(original, latest) => Some(latest.clone()),
        // When request coverage is truncated the original request is unknown;
        // do not double-claim the newest row as a distinct instruction.
        _ => None,
    };
    let latest_instruction_is_distinct = latest_instruction.is_some();

    let reply = latest_request.as_ref().and_then(|instruction| {
        let turn = resolved_turn.as_deref()?;
        matching_replies(scope, references, instruction, turn)
            .into_iter()
            .max_by(|left, right| compare_message_order(&left.message, &right.message, true))
    });
    let reply_finality = reply.as_ref().map(|reply| match reply.finality {
        Some(ReplyFinality::Complete) => ReplyFinality::Complete,
        Some(ReplyFinality::Latest) | None => ReplyFinality::Latest,
    });
    let reply_absence = if reply.is_some() || latest_request.is_none() {
        ReplyAbsence::None
    } else if references.replies_truncated {
        ReplyAbsence::ReplyUnavailable
    } else {
        ReplyAbsence::UnansweredRequest
    };
    let pending_question = if reply_absence == ReplyAbsence::UnansweredRequest {
        latest_request.clone()
    } else {
        None
    };

    ConversationSelection {
        scope: scope.clone(),
        turn_id: resolved_turn,
        coverage,
        truncated,
        original_request,
        latest_request,
        latest_instruction,
        latest_instruction_is_distinct,
        pending_question,
        reply,
        reply_finality,
        reply_absence,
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

    fn scope(source_id: &str, worker: Option<&str>, turn: Option<&str>) -> ConversationScope {
        ConversationScope {
            source_id: source(source_id),
            session_id: "session".into(),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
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
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(selected.latest_instruction.as_ref().unwrap().event_id, "u3");
        assert!(selected.latest_instruction_is_distinct);
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u3");
        assert!(selected.reply.is_none());
        assert_eq!(selected.reply_finality, None);
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);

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
        assert_eq!(completed.pending_question, None);
        assert_eq!(completed.reply_absence, ReplyAbsence::None);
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
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);

        let unscoped = select_conversation(
            &ConversationScope {
                turn_id: None,
                ..scope
            },
            &references,
        );
        assert_eq!(unscoped.turn_id.as_deref(), Some("turn-1"));
        assert_eq!(unscoped.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(unscoped.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert!(unscoped.reply.is_none());
        assert_eq!(unscoped.pending_question.as_ref().unwrap().event_id, "u2");
        assert_eq!(unscoped.reply_absence, ReplyAbsence::UnansweredRequest);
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
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);
    }

    #[test]
    fn replay_keeps_assignment_distinct_follow_up_and_own_turn_reply() {
        let scope = scope("harness.opencode", None, None);
        let references = ConversationReferences {
            requests: vec![
                message(
                    "harness.opencode",
                    "session",
                    None,
                    "turn-1",
                    "check-refund",
                    10,
                ),
                message(
                    "harness.opencode",
                    "session",
                    None,
                    "turn-2",
                    "go-ahead",
                    30,
                ),
            ],
            replies: vec![
                reply(
                    message(
                        "harness.opencode",
                        "session",
                        None,
                        "turn-1",
                        "refunds-duplicated",
                        20,
                    ),
                    Some("check-refund"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message(
                        "harness.opencode",
                        "session",
                        None,
                        "turn-2",
                        "fixed-it",
                        40,
                    ),
                    Some("go-ahead"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(
            selected.original_request.as_ref().unwrap().event_id,
            "check-refund"
        );
        assert_eq!(
            selected.latest_instruction.as_ref().unwrap().event_id,
            "go-ahead"
        );
        assert!(selected.latest_instruction_is_distinct);
        assert_eq!(
            selected.reply.as_ref().unwrap().message.event_id,
            "fixed-it"
        );
        assert_eq!(selected.reply_finality, Some(ReplyFinality::Complete));
        assert_eq!(selected.reply_absence, ReplyAbsence::None);
        assert!(selected.pending_question.is_none());
        assert_eq!(selected.coverage, ConversationCoverage::Complete);
        assert!(!selected.truncated);
    }

    #[test]
    fn completed_run_without_visible_reply_has_no_reply_and_keeps_request_unpaired() {
        let scope = scope("harness.opencode", None, None);
        let references = ConversationReferences {
            requests: vec![
                message(
                    "harness.opencode",
                    "session",
                    None,
                    "turn-1",
                    "check-refund",
                    10,
                ),
                message(
                    "harness.opencode",
                    "session",
                    None,
                    "turn-2",
                    "go-ahead",
                    30,
                ),
            ],
            replies: vec![
                reply(
                    message(
                        "harness.opencode",
                        "session",
                        None,
                        "turn-1",
                        "refunds-duplicated",
                        20,
                    ),
                    Some("check-refund"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-2", "hidden", 40),
                    Some("go-ahead"),
                    ReplyVisibility::Hidden,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(
            selected.original_request.as_ref().unwrap().event_id,
            "check-refund"
        );
        assert_eq!(
            selected.latest_instruction.as_ref().unwrap().event_id,
            "go-ahead"
        );
        assert_eq!(selected.turn_id.as_deref(), Some("turn-2"));
        assert!(selected.reply.is_none());
        assert_eq!(selected.reply_finality, None);
        // The orchestrator combines this with lifecycle evidence to render
        // "no reply captured" for a completed run instead of waiting.
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);
        assert_eq!(
            selected.pending_question.as_ref().unwrap().event_id,
            "go-ahead"
        );
    }

    #[test]
    fn explicit_turn_inspection_stays_scoped_to_selected_turn() {
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-2", "u2", 30),
                message("harness.opencode", "session", None, "turn-3", "u3", 50),
            ],
            replies: vec![
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a1", 20),
                    Some("u1"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-2", "a2", 40),
                    Some("u2"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-3", "a3", 60),
                    Some("u3"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };

        let turn_two = select_conversation(
            &scope("harness.opencode", None, Some("turn-2")),
            &references,
        );
        assert_eq!(turn_two.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(turn_two.original_request.as_ref().unwrap().event_id, "u2");
        assert!(turn_two.latest_instruction.is_none());
        assert!(!turn_two.latest_instruction_is_distinct);
        assert_eq!(turn_two.reply.as_ref().unwrap().message.event_id, "a2");
        assert!(turn_two.pending_question.is_none());
        assert_eq!(turn_two.reply_absence, ReplyAbsence::None);

        let missing = select_conversation(
            &scope("harness.opencode", None, Some("turn-missing")),
            &references,
        );
        assert_eq!(missing.turn_id.as_deref(), Some("turn-missing"));
        assert!(missing.original_request.is_none());
        assert!(missing.latest_instruction.is_none());
        assert!(missing.pending_question.is_none());
        assert!(missing.reply.is_none());
        assert_eq!(missing.reply_absence, ReplyAbsence::None);
    }

    #[test]
    fn sibling_worker_answer_never_appears() {
        let references = ConversationReferences {
            requests: vec![
                message("harness.a", "shared", Some("worker-a"), "turn-1", "u1", 10),
                message("harness.a", "shared", Some("worker-a"), "turn-2", "u2", 30),
                message("harness.a", "shared", Some("worker-b"), "turn-1", "u1", 10),
                message("harness.a", "shared", Some("worker-b"), "turn-2", "u2", 30),
            ],
            replies: vec![
                reply(
                    message("harness.a", "shared", Some("worker-b"), "turn-2", "a1", 40),
                    Some("u2"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.b", "shared", Some("worker-a"), "turn-2", "a1", 40),
                    Some("u2"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };

        let scope_a = ConversationScope {
            session_id: "shared".into(),
            ..scope("harness.a", Some("worker-a"), None)
        };
        let worker_a = select_conversation(&scope_a, &references);
        assert_eq!(worker_a.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(worker_a.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(worker_a.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert!(worker_a.reply.is_none());
        assert_eq!(worker_a.pending_question.as_ref().unwrap().event_id, "u2");
        assert_eq!(worker_a.reply_absence, ReplyAbsence::UnansweredRequest);

        let main_scope = ConversationScope {
            session_id: "shared".into(),
            ..scope("harness.a", None, None)
        };
        let ownerless = select_conversation(&main_scope, &references);
        assert!(ownerless.original_request.is_none());
        assert!(ownerless.pending_question.is_none());
        assert!(ownerless.reply.is_none());
        assert_eq!(ownerless.reply_absence, ReplyAbsence::None);
    }

    #[test]
    fn truncated_request_history_cannot_claim_original_or_distinct_instruction() {
        let scope = scope("harness.opencode", None, None);
        let requests = vec![
            message("harness.opencode", "session", None, "turn-2", "u2", 30),
            message("harness.opencode", "session", None, "turn-3", "u3", 50),
        ];
        let answered = ConversationReferences {
            requests: requests.clone(),
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-3", "a3", 60),
                Some("u3"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            requests_truncated: true,
            ..Default::default()
        };
        let selected = select_conversation(&scope, &answered);
        assert!(selected.truncated);
        assert_eq!(selected.coverage, ConversationCoverage::Partial);
        assert_eq!(selected.turn_id.as_deref(), Some("turn-3"));
        assert!(selected.original_request.is_none());
        assert!(selected.latest_instruction.is_none());
        assert!(!selected.latest_instruction_is_distinct);
        assert_eq!(selected.reply.as_ref().unwrap().message.event_id, "a3");
        assert!(selected.pending_question.is_none());
        assert_eq!(selected.reply_absence, ReplyAbsence::None);

        let unanswered = ConversationReferences {
            requests,
            requests_truncated: true,
            ..Default::default()
        };
        let selected = select_conversation(&scope, &unanswered);
        assert!(selected.original_request.is_none());
        assert!(selected.latest_instruction.is_none());
        assert_eq!(selected.turn_id.as_deref(), Some("turn-3"));
        assert!(selected.reply.is_none());
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u3");
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);
    }

    #[test]
    fn truncated_reply_metadata_never_claims_reply_or_unanswered_request() {
        let scope = scope("harness.opencode", None, None);
        let requests = vec![
            message("harness.opencode", "session", None, "turn-1", "u1", 10),
            message("harness.opencode", "session", None, "turn-2", "u2", 30),
        ];
        let missing = ConversationReferences {
            requests: requests.clone(),
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-1", "a1", 20),
                Some("u1"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            replies_truncated: true,
            ..Default::default()
        };
        let selected = select_conversation(&scope, &missing);
        assert!(selected.truncated);
        assert_eq!(selected.coverage, ConversationCoverage::Partial);
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(selected.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert_eq!(selected.turn_id.as_deref(), Some("turn-2"));
        assert!(selected.reply.is_none());
        assert!(selected.pending_question.is_none());
        assert_eq!(selected.reply_absence, ReplyAbsence::ReplyUnavailable);

        let found = ConversationReferences {
            requests,
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-2", "a2", 40),
                Some("u2"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            replies_truncated: true,
            ..Default::default()
        };
        let selected = select_conversation(&scope, &found);
        assert_eq!(selected.reply.as_ref().unwrap().message.event_id, "a2");
        assert!(selected.pending_question.is_none());
        assert_eq!(selected.reply_absence, ReplyAbsence::None);
        assert_eq!(selected.coverage, ConversationCoverage::Partial);
    }

    #[test]
    fn mismatched_in_reply_to_and_prior_turn_replies_are_excluded() {
        let scope = scope("harness.opencode", None, None);
        let references = ConversationReferences {
            requests: vec![
                message("harness.opencode", "session", None, "turn-1", "u1", 10),
                message("harness.opencode", "session", None, "turn-2", "u2", 30),
            ],
            replies: vec![
                reply(
                    message("harness.opencode", "session", None, "turn-1", "a-old", 50),
                    Some("u1"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message(
                        "harness.opencode",
                        "session",
                        None,
                        "turn-2",
                        "a-before",
                        20,
                    ),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
                reply(
                    message("harness.opencode", "session", None, "turn-2", "a-wrong", 40),
                    Some("other-request"),
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                ),
            ],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert_eq!(selected.original_request.as_ref().unwrap().event_id, "u1");
        assert_eq!(selected.latest_instruction.as_ref().unwrap().event_id, "u2");
        assert_eq!(selected.turn_id.as_deref(), Some("turn-2"));
        assert!(selected.reply.is_none());
        assert_eq!(selected.pending_question.as_ref().unwrap().event_id, "u2");
        assert_eq!(selected.reply_absence, ReplyAbsence::UnansweredRequest);
    }

    #[test]
    fn same_timestamp_ties_are_deterministic_regardless_of_input_order() {
        let scope = scope("harness.opencode", None, None);
        let requests = vec![
            message("harness.opencode", "session", None, "turn-1", "u-b", 10),
            message("harness.opencode", "session", None, "turn-1", "u-a", 10),
        ];
        let replies = vec![
            reply(
                message("harness.opencode", "session", None, "turn-1", "a-b", 20),
                Some("u-b"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            ),
            reply(
                message("harness.opencode", "session", None, "turn-1", "a-a", 20),
                Some("u-b"),
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            ),
        ];
        let forward = select_conversation(
            &scope,
            &ConversationReferences {
                requests: requests.clone(),
                replies: replies.clone(),
                ..Default::default()
            },
        );
        let mut reversed_requests = requests;
        reversed_requests.reverse();
        let mut reversed_replies = replies;
        reversed_replies.reverse();
        let reversed = select_conversation(
            &scope,
            &ConversationReferences {
                requests: reversed_requests,
                replies: reversed_replies,
                ..Default::default()
            },
        );
        assert_eq!(forward, reversed);
        assert_eq!(forward.original_request.as_ref().unwrap().event_id, "u-a");
        assert_eq!(forward.latest_instruction.as_ref().unwrap().event_id, "u-b");
        assert_eq!(forward.reply.as_ref().unwrap().message.event_id, "a-b");

        // A reply at the same timestamp as its request sorts after the user
        // message by contract and pairs with that request.
        let same_timestamp = select_conversation(
            &scope,
            &ConversationReferences {
                requests: vec![message(
                    "harness.opencode",
                    "session",
                    None,
                    "turn-1",
                    "u1",
                    10,
                )],
                replies: vec![reply(
                    message("harness.opencode", "session", None, "turn-1", "a1", 10),
                    None,
                    ReplyVisibility::Visible,
                    Some(ReplyFinality::Complete),
                )],
                ..Default::default()
            },
        );
        assert_eq!(
            same_timestamp.reply.as_ref().unwrap().message.event_id,
            "a1"
        );

        // Identical timestamp, revision and event ID across turns are ordered
        // by turn ID without depending on input order.
        let cross_turn_requests = vec![
            message("harness.opencode", "session", None, "turn-2", "u1", 10),
            message("harness.opencode", "session", None, "turn-1", "u1", 10),
        ];
        let turn_forward = select_conversation(
            &scope,
            &ConversationReferences {
                requests: cross_turn_requests.clone(),
                ..Default::default()
            },
        );
        let mut turn_reversed_requests = cross_turn_requests;
        turn_reversed_requests.reverse();
        let turn_reversed = select_conversation(
            &scope,
            &ConversationReferences {
                requests: turn_reversed_requests,
                ..Default::default()
            },
        );
        assert_eq!(turn_forward, turn_reversed);
        assert_eq!(turn_forward.turn_id.as_deref(), Some("turn-2"));
        assert_eq!(
            turn_forward.original_request.as_ref().unwrap().turn_id,
            "turn-1"
        );
        assert_eq!(
            turn_forward.latest_instruction.as_ref().unwrap().turn_id,
            "turn-2"
        );
    }

    #[test]
    fn requests_empty_with_replies_only_selects_nothing() {
        let scope = scope("harness.opencode", None, None);
        let references = ConversationReferences {
            replies: vec![reply(
                message("harness.opencode", "session", None, "turn-1", "a1", 20),
                None,
                ReplyVisibility::Visible,
                Some(ReplyFinality::Complete),
            )],
            ..Default::default()
        };
        let selected = select_conversation(&scope, &references);
        assert!(selected.turn_id.is_none());
        assert!(selected.original_request.is_none());
        assert!(selected.latest_instruction.is_none());
        assert!(selected.pending_question.is_none());
        assert!(selected.reply.is_none());
        assert_eq!(selected.reply_absence, ReplyAbsence::None);
        assert_eq!(selected.coverage, ConversationCoverage::Complete);
    }
}
