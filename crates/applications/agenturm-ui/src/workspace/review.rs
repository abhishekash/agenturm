//! Outcome-first Review presentation for the Overview inspector and split-pane
//! detail areas.
//!
//! This module is presentation-only and provider-neutral. It consumes the
//! shared [`crate::outcome::ReviewOutcome`] built from admitted metadata and an
//! already-authorized conversation page; it never reads a source, grant or
//! stored body. Unauthorized conversation text is never rendered: only an
//! `Available` review part with text can enter a section, and any other state
//! contributes at most a concise status or action.
//!
//! Reading order is fixed: Request, Follow-up (only when distinct), Agent
//! reported, Observed work, Needs attention. Empty sections are omitted. The
//! most useful next action is rendered once in a pinned row (or inline when it
//! is the reply permission action), using only keys the existing Overview
//! handlers implement.

use crate::OverviewAction;
use crate::outcome::{
    ActionIntent, AgentCondition, DisclosureState, FactKind, NextAction, ReviewOutcome, ReviewText,
};
use crate::theme;
use crate::visible_text;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Maximum observed-work rows before the rest are summarized with an omission
/// marker. Keeps Review readable without hiding the core evidence.
const MAX_OBSERVED_FACTS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReviewSectionKind {
    Request,
    FollowUp,
    AgentReported,
    ObservedWork,
    NeedsAttention,
}

impl ReviewSectionKind {
    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Request => "REQUEST",
            Self::FollowUp => "FOLLOW-UP",
            Self::AgentReported => "AGENT REPORTED",
            Self::ObservedWork => "OBSERVED WORK",
            Self::NeedsAttention => "NEEDS ATTENTION",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReviewBlock {
    /// Multi-line prose or code; paragraph breaks are preserved.
    Prose(String),
    /// A plain-language label and value (observed work).
    Labeled { label: String, value: String },
    /// One unresolved issue or decision.
    Bullet(String),
    /// Muted status, omission or metadata marker.
    Note(String),
    /// A concise combined status/action line, e.g. permission enable.
    Action {
        prefix: String,
        key: Option<String>,
        label: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewSection {
    pub(crate) kind: ReviewSectionKind,
    pub(crate) blocks: Vec<ReviewBlock>,
}

/// One displayed next action. `text` is the exact human line without the
/// leading `Next` label; `inline` means it is already rendered inside a
/// section (never repeated as a pinned footer row).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewAction {
    pub(crate) prefix: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) label: String,
    pub(crate) intent: Option<ActionIntent>,
    pub(crate) inline: bool,
}

impl ReviewAction {
    pub(crate) fn text(&self) -> String {
        let action = match (&self.key, self.label.trim()) {
            (Some(key), label) if !label.is_empty() => format!("{key} {label}"),
            (_, label) => label.to_owned(),
        };
        match self
            .prefix
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(prefix) if !action.is_empty() => format!("{prefix} · {action}"),
            Some(prefix) => prefix.to_owned(),
            None => action,
        }
    }
}

/// Extra context available at the Overview call site that is not part of the
/// shared outcome contract: whether the exact reply reader entry exists,
/// whether the conversation excerpt was truncated, the reply completion
/// boundary, and the existing exact-evidence contextual action.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReviewContext<'a> {
    pub(crate) reply_readable: bool,
    pub(crate) reply_truncated: bool,
    pub(crate) reply_finality: Option<crate::workbench::ReplyFinality>,
    pub(crate) contextual_action: Option<&'a OverviewAction>,
    /// A pending question has not been answered in this turn. Any earlier
    /// reply on the same page must never be paired with it.
    pub(crate) pending_question: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReviewLineStyle {
    Heading,
    Body,
    Labeled,
    Muted,
    Action,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewLine {
    pub(crate) text: String,
    pub(crate) style: ReviewLineStyle,
    pub(crate) label_end: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ReviewRender {
    /// Effective clamped scroll used for this frame.
    pub(crate) scroll: usize,
    pub(crate) scroll_limit: usize,
    pub(crate) content_lines: usize,
    pub(crate) visible_lines: usize,
    pub(crate) pinned_lines: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReviewView {
    sections: Vec<ReviewSection>,
    next_action: Option<ReviewAction>,
}

fn inline_text(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let visible = visible_text(&joined);
    (!visible.trim().is_empty()).then_some(visible)
}

fn normalize_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Sanitize multiline text while preserving paragraph/code line breaks.
fn clean_multiline(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = visible_text(raw.trim_end());
        lines.push(line);
    }
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let mut output: Vec<String> = Vec::new();
    let mut blank = false;
    for line in lines {
        if line.trim().is_empty() {
            if !blank {
                output.push(String::new());
            }
            blank = true;
        } else {
            output.push(line);
            blank = false;
        }
    }
    output.join("\n")
}

fn is_truncation_notice(line: &str) -> bool {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("[truncated excerpt")
        || (trimmed.starts_with('[') && trimmed.ends_with(']') && lower.contains("truncated"))
        || lower.starts_with("truncated excerpt:")
}

/// Split an authorized excerpt from any source truncation notice so Review
/// can show a concise omission marker instead of leaking record/diagnostic
/// detail or silently dropping the partial boundary.
fn extract_body(text: &str) -> (String, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if is_truncation_notice(raw) {
            truncated = true;
            continue;
        }
        kept.push(raw);
    }
    let body = clean_multiline(&kept.join("\n"));
    if body.is_empty() {
        (String::new(), truncated)
    } else {
        (body, truncated)
    }
}

/// Metadata facts, attention reasons and action labels must not carry raw
/// source IDs, CLI invocations, token accounting or status-bar filler into the
/// ordinary Review view. Authorized user/agent prose is never passed here.
fn metadata_noise(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("harness.")
        || lower.contains("--source-id")
        || lower.contains("agenturm content")
        || lower.contains("source_id")
        || lower.contains("source-id")
    {
        return true;
    }
    let token_accounting = lower.contains("token")
        && (lower.chars().any(|ch| ch.is_ascii_digit())
            || lower.contains("input")
            || lower.contains("output")
            || lower.contains("usage")
            || lower.contains("count")
            || lower.contains("cost"));
    if token_accounting {
        return true;
    }
    if lower.contains("activity · ctrl+r")
        || lower.contains("s activity ·")
        || lower.contains("work log · ctrl+r")
        || lower.contains("s work log ·")
        || lower.starts_with("open  ")
    {
        return true;
    }
    lower.starts_with("operation ")
        || matches!(
            lower.as_str(),
            "operation"
                | "operations"
                | "activity"
                | "work"
                | "recent work"
                | "no outcome recorded"
                | "no data in this view yet"
        )
}

fn internal_reference_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if lower.contains("harness.")
        || lower.contains("source_id")
        || lower.contains("--source-id")
        || lower.contains("agenturm content")
    {
        return true;
    }
    let core = token.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_');
    if core.len() >= 7
        && core.chars().all(|ch| ch.is_ascii_hexdigit())
        && (core.len() >= 12 || core.chars().any(|ch| ch.is_ascii_digit()))
    {
        return true;
    }
    core.len() >= 8
        && core.contains('_')
        && core
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn strip_internal_reference_tokens(text: &str) -> Option<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let filtered: Vec<&str> = tokens
        .iter()
        .copied()
        .filter(|token| !internal_reference_token(token))
        .collect();
    if filtered.len() == tokens.len() {
        return (!text.trim().is_empty()).then(|| text.to_owned());
    }
    let kept = filtered.join(" ");
    let kept = kept
        .trim()
        .trim_end_matches([' ', ':', ';', ',', '·', '-', '—'])
        .trim();
    (!kept.is_empty()).then(|| kept.to_owned())
}

/// Sanitize non-prose metadata (outcome facts, reasons, action labels) for
/// ordinary primary surfaces: no source IDs, raw commit hashes, provider
/// machine reason codes or CLI invocations.
pub(crate) fn plain_metadata(text: &str) -> Option<String> {
    let joined = inline_text(text)?;
    if metadata_noise(&joined) {
        return None;
    }
    let stripped = strip_internal_reference_tokens(&joined)?;
    (!metadata_noise(&stripped)).then_some(stripped)
}

fn clean_meta(text: &str) -> Option<String> {
    plain_metadata(text)
}

#[derive(Default)]
struct DraftSections {
    request: Vec<ReviewBlock>,
    follow_up: Vec<ReviewBlock>,
    reported: Vec<ReviewBlock>,
    observed: Vec<ReviewBlock>,
    attention: Vec<ReviewBlock>,
}

impl DraftSections {
    fn into_sections(self) -> Vec<ReviewSection> {
        [
            (ReviewSectionKind::Request, self.request),
            (ReviewSectionKind::FollowUp, self.follow_up),
            (ReviewSectionKind::AgentReported, self.reported),
            (ReviewSectionKind::ObservedWork, self.observed),
            (ReviewSectionKind::NeedsAttention, self.attention),
        ]
        .into_iter()
        .filter(|(_, blocks)| !blocks.is_empty())
        .map(|(kind, blocks)| ReviewSection { kind, blocks })
        .collect()
    }
}

fn push_authorized_text(
    blocks: &mut Vec<ReviewBlock>,
    text: &ReviewText,
    truncated_context: bool,
    noun: &str,
) -> Option<String> {
    match text.state {
        DisclosureState::Available => {
            let raw = text.text.as_deref().unwrap_or_default();
            let (body, mut truncated) = extract_body(raw);
            truncated |= truncated_context;
            if body.is_empty() {
                if truncated {
                    blocks.push(ReviewBlock::Note(format!("… {noun} excerpt is truncated")));
                }
                return None;
            }
            blocks.push(ReviewBlock::Prose(body.clone()));
            if truncated {
                blocks.push(ReviewBlock::Note(format!("… {noun} excerpt is truncated")));
            }
            Some(body)
        }
        DisclosureState::NeedsPermission => {
            let note = match noun {
                "Reply" => "Agent reply hidden",
                "Request" => "Request hidden · approval needed",
                _ => "Instruction hidden · approval needed",
            };
            blocks.push(ReviewBlock::Note(note.into()));
            None
        }
        DisclosureState::Denied => {
            blocks.push(ReviewBlock::Note(format!("{noun} not authorized")));
            None
        }
        DisclosureState::Stale => {
            blocks.push(ReviewBlock::Note(format!("{noun} is stale")));
            None
        }
        DisclosureState::Unavailable => {
            let notice = text
                .notice
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let note = if noun == "Reply" && notice.contains("no reply") {
                "No reply captured for this turn".to_owned()
            } else {
                format!("{noun} unavailable")
            };
            blocks.push(ReviewBlock::Note(note));
            None
        }
    }
}

fn reply_has_body(outcome: &ReviewOutcome) -> bool {
    outcome.reply.as_ref().is_some_and(|reply| {
        reply.state == DisclosureState::Available
            && reply
                .text
                .as_deref()
                .is_some_and(|text| !extract_body(text).0.is_empty() || extract_body(text).1)
    })
}

fn permission_enable_action(outcome: &ReviewOutcome) -> Option<ReviewAction> {
    let reply = outcome.reply.as_ref()?;
    if reply.state != DisclosureState::NeedsPermission
        || !outcome.reply_can_enable
        || outcome.reply_access_source.is_none()
    {
        return None;
    }
    Some(ReviewAction {
        prefix: Some("Agent reply hidden".into()),
        key: Some("a".into()),
        label: "Enable replies".into(),
        intent: Some(ActionIntent::EnableReplies),
        inline: false,
    })
}

fn contextual_action(action: &OverviewAction) -> Option<ReviewAction> {
    let label = clean_meta(action.label)?;
    let key = action.key.trim();
    let key = if key.is_empty() {
        "Enter".to_owned()
    } else {
        visible_text(key)
    };
    Some(ReviewAction {
        prefix: None,
        key: Some(key),
        label,
        intent: Some(ActionIntent::InspectEvidence),
        inline: false,
    })
}

fn map_next_action(
    action: &NextAction,
    reply_available: bool,
    reply_readable: bool,
    access_available: bool,
) -> Option<ReviewAction> {
    let label = clean_meta(&action.label)?;
    let can_read = reply_available && reply_readable;
    let key = match action.intent {
        ActionIntent::ReadReply if !can_read => return None,
        ActionIntent::ReadReply => Some("r".to_owned()),
        ActionIntent::EnableReplies => {
            if !access_available {
                return None;
            }
            Some("a".to_owned())
        }
        ActionIntent::OpenActivity | ActionIntent::InspectEvidence => action
            .key
            .filter(|key| matches!(key, 's' | 'A' | 'u' | 'c' | 'K' | 't' | 'P'))
            .map(|key| key.to_string())
            .or_else(|| Some("s".to_owned())),
        ActionIntent::InspectAccess => action
            .key
            .filter(|key| *key == 'a' && access_available)
            .map(|key| key.to_string()),
        ActionIntent::OpenReview => Some("Ctrl+R".to_owned()),
        ActionIntent::MarkReviewed | ActionIntent::Retry => None,
    };
    Some(ReviewAction {
        prefix: None,
        key,
        label,
        intent: Some(action.intent),
        inline: false,
    })
}

fn observed_blocks(
    outcome: &ReviewOutcome,
    attention_keys: &std::collections::BTreeSet<String>,
) -> (Vec<ReviewBlock>, Vec<String>) {
    let mut candidates: Vec<(FactKind, String)> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for fact in &outcome.observed_work {
        let Some(value) = clean_meta(&fact.text) else {
            continue;
        };
        let key = normalize_key(&value);
        // A failed check belongs under Needs attention so it is not repeated
        // verbatim in both sections.
        if attention_keys.contains(&key) || !seen.insert(key) {
            continue;
        }
        candidates.push((fact.kind, value));
    }
    let mut selected = std::collections::BTreeSet::new();
    if candidates.len() <= MAX_OBSERVED_FACTS {
        selected.extend(0..candidates.len());
    } else {
        // Keep category diversity: show one representative of each available
        // kind before filling remaining slots in recorded order.
        for kind in [
            FactKind::Activity,
            FactKind::Change,
            FactKind::Check,
            FactKind::Git,
            FactKind::Failure,
        ] {
            if selected.len() >= MAX_OBSERVED_FACTS {
                break;
            }
            if let Some(index) = candidates
                .iter()
                .position(|(candidate, _)| *candidate == kind)
            {
                selected.insert(index);
            }
        }
        for index in 0..candidates.len() {
            if selected.len() >= MAX_OBSERVED_FACTS {
                break;
            }
            selected.insert(index);
        }
    }
    let mut blocks = Vec::new();
    let mut rendered = Vec::new();
    for (index, (kind, value)) in candidates.iter().enumerate() {
        if !selected.contains(&index) {
            continue;
        }
        let label = match kind {
            FactKind::Activity => "Activity",
            FactKind::Change => "Changes",
            FactKind::Check => "Checks",
            FactKind::Git => "Git",
            FactKind::Failure => "Failures",
        };
        blocks.push(ReviewBlock::Labeled {
            label: label.into(),
            value: value.clone(),
        });
        rendered.push(value.clone());
    }
    let omitted = candidates.len().saturating_sub(selected.len());
    if omitted > 0 {
        let noun = if omitted == 1 { "item" } else { "items" };
        blocks.push(ReviewBlock::Note(format!(
            "… {omitted} more observed {noun}"
        )));
    }
    (blocks, rendered)
}

fn attention_blocks(
    outcome: &ReviewOutcome,
) -> (Vec<ReviewBlock>, std::collections::BTreeSet<String>) {
    let mut blocks = Vec::new();
    let mut keys = std::collections::BTreeSet::new();
    let mut seen = std::collections::BTreeSet::new();
    for item in &outcome.needs_attention {
        let Some(reason) = clean_meta(&item.reason) else {
            continue;
        };
        let key = normalize_key(&reason);
        if !seen.insert(key.clone()) {
            continue;
        }
        keys.insert(key);
        blocks.push(ReviewBlock::Bullet(reason));
    }
    (blocks, keys)
}

impl ReviewView {
    /// Build Review directly from one session and its optional exact
    /// conversation page. Used by the full-screen Overview inspector and
    /// reusable by a wide split-pane detail area.
    #[allow(dead_code)] // Also called from split-pane detail call sites.
    pub(crate) fn from_session(
        session: &super::RecordedSession,
        conversation: Option<&super::ConversationPage>,
        context: &ReviewContext<'_>,
    ) -> Self {
        Self::build(
            &crate::outcome::review_outcome(session, conversation),
            context,
        )
    }

    /// Build the pure Review view from the shared outcome plus optional exact
    /// reader/action context. Never invents facts or content.
    pub(crate) fn build(outcome: &ReviewOutcome, context: &ReviewContext<'_>) -> Self {
        let mut draft = DraftSections::default();
        let mut request_body = None;
        if let Some(request) = outcome.request.as_ref() {
            request_body = push_authorized_text(&mut draft.request, request, false, "Request");
        }
        if let Some(follow_up) = outcome.follow_up.as_ref() {
            let mut candidate = Vec::new();
            let body = push_authorized_text(&mut candidate, follow_up, false, "Instruction");
            let duplicate = match (&request_body, &body) {
                (Some(request), Some(follow_up)) => {
                    normalize_key(request) == normalize_key(follow_up)
                }
                _ => false,
            };
            if !duplicate {
                draft.follow_up = candidate;
            }
        }

        let reply_state_permission = !context.pending_question
            && outcome
                .reply
                .as_ref()
                .is_some_and(|reply| reply.state == DisclosureState::NeedsPermission);
        let permission_action = if context.pending_question {
            None
        } else {
            permission_enable_action(outcome)
        };
        let reply_available = !context.pending_question && reply_has_body(outcome);
        let mut reply_now_available = false;

        if context.pending_question {
            let note = if outcome.condition == AgentCondition::Working {
                "Waiting for a reply"
            } else {
                "No reply captured for this turn"
            };
            draft.reported.push(ReviewBlock::Note(note.into()));
        } else if reply_available {
            if let Some(reply) = outcome.reply.as_ref() {
                let (body, truncated) = extract_body(reply.text.as_deref().unwrap_or_default());
                if let Some(finality) = context.reply_finality
                    && finality == crate::workbench::ReplyFinality::Latest
                {
                    draft
                        .reported
                        .push(ReviewBlock::Note("Latest reply".into()));
                }
                if !body.is_empty() {
                    draft.reported.push(ReviewBlock::Prose(body));
                    reply_now_available = true;
                }
                if truncated || context.reply_truncated {
                    draft
                        .reported
                        .push(ReviewBlock::Note("… Reply excerpt is truncated".into()));
                }
            }
        } else if let Some(reply) = outcome.reply.as_ref() {
            match reply.state {
                DisclosureState::NeedsPermission => {
                    if permission_action.is_none() {
                        draft
                            .reported
                            .push(ReviewBlock::Note("Agent reply hidden".into()));
                    }
                }
                DisclosureState::Denied => {
                    draft
                        .reported
                        .push(ReviewBlock::Note("Agent reply not authorized".into()));
                }
                DisclosureState::Unavailable => {
                    let notice = reply
                        .notice
                        .as_deref()
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let note = if notice.contains("no reply") {
                        "No reply captured for this turn"
                    } else {
                        "Agent reply unavailable"
                    };
                    draft.reported.push(ReviewBlock::Note(note.into()));
                }
                DisclosureState::Stale => {
                    draft
                        .reported
                        .push(ReviewBlock::Note("Agent reply is stale".into()));
                }
                DisclosureState::Available => {}
            }
        }

        let (attention, attention_keys) = attention_blocks(outcome);
        draft.attention = attention;
        let (observed, _) = observed_blocks(outcome, &attention_keys);
        draft.observed = observed;

        let access_available = outcome.reply_access_source.is_some();
        let read_reply = (reply_now_available && context.reply_readable).then(|| ReviewAction {
            prefix: None,
            key: Some("r".into()),
            label: "Read agent reply".into(),
            intent: Some(ActionIntent::ReadReply),
            inline: false,
        });
        let contextual = context.contextual_action.and_then(contextual_action);
        let mapped = outcome.next_action.as_ref().and_then(|action| {
            map_next_action(
                action,
                reply_available,
                context.reply_readable,
                access_available,
            )
        });
        let activity = ReviewAction {
            prefix: None,
            key: Some("s".into()),
            label: "Open Activity".into(),
            intent: Some(ActionIntent::OpenActivity),
            inline: false,
        };

        let mut next_action = match outcome.condition {
            AgentCondition::NeedsAttention => contextual
                .clone()
                .or(mapped)
                .or(permission_action.clone())
                .or(read_reply.clone())
                .or(Some(activity)),
            AgentCondition::Working => mapped
                .or(contextual.clone())
                .or(read_reply.clone())
                .or(permission_action.clone())
                .or(Some(activity)),
            AgentCondition::Completed | AgentCondition::Other => read_reply
                .or(permission_action.clone())
                .or(contextual.clone())
                .or(mapped)
                .or(Some(activity)),
        };

        // If the permission enable action is the chosen next action it is
        // rendered once in the pinned row. Otherwise it stays visible inline in
        // the Agent reported section so first-use approval is never hidden.
        if let Some(permission) = permission_action {
            let chosen_permission = next_action
                .as_ref()
                .is_some_and(|action| action.intent == Some(ActionIntent::EnableReplies));
            if chosen_permission {
                if let Some(action) = next_action.as_mut() {
                    action.inline = false;
                }
                // The pinned action itself states that the reply is hidden, so
                // no empty Agent reported heading is emitted.
                if draft.reported.len() == 1
                    && matches!(
                        draft.reported.first(),
                        Some(ReviewBlock::Note(note)) if note == "Agent reply hidden"
                    )
                {
                    draft.reported.clear();
                }
            } else {
                draft.reported.insert(
                    0,
                    ReviewBlock::Action {
                        prefix: permission.prefix.unwrap_or_default(),
                        key: permission.key,
                        label: permission.label,
                    },
                );
            }
        } else if reply_state_permission && draft.reported.is_empty() {
            draft
                .reported
                .push(ReviewBlock::Note("Agent reply hidden".into()));
        }
        if next_action.as_ref().is_some_and(|action| {
            action.intent == Some(ActionIntent::EnableReplies)
                && draft.reported.len() == 1
                && matches!(
                    draft.reported.first(),
                    Some(ReviewBlock::Note(note)) if note == "Agent reply hidden"
                )
        }) {
            draft.reported.clear();
        }
        if outcome.reply_can_revoke {
            draft.reported.push(ReviewBlock::Note(
                super::assistant_access::SHARED_ACCESS_ACTION.into(),
            ));
        }

        Self {
            sections: draft.into_sections(),
            next_action,
        }
    }

    #[allow(dead_code)] // Consumed by the split-pane inspector and focused tests.
    pub(crate) fn sections(&self) -> &[ReviewSection] {
        &self.sections
    }

    #[allow(dead_code)] // Consumed by split-pane callers and focused tests.
    pub(crate) fn next_action(&self) -> Option<&ReviewAction> {
        self.next_action.as_ref()
    }

    fn push_wrapped(lines: &mut Vec<ReviewLine>, text: &str, width: usize, style: ReviewLineStyle) {
        if text.is_empty() {
            lines.push(ReviewLine {
                text: String::new(),
                style,
                label_end: None,
            });
            return;
        }
        for wrapped in theme::wrap_words(text, width) {
            lines.push(ReviewLine {
                text: wrapped,
                style,
                label_end: None,
            });
        }
    }

    fn push_block(lines: &mut Vec<ReviewLine>, block: &ReviewBlock, width: usize) {
        match block {
            ReviewBlock::Prose(text) => {
                for raw in text.split('\n') {
                    if raw.trim().is_empty() {
                        if lines.last().is_some_and(|line| !line.text.is_empty()) {
                            lines.push(ReviewLine {
                                text: String::new(),
                                style: ReviewLineStyle::Body,
                                label_end: None,
                            });
                        }
                        continue;
                    }
                    Self::push_wrapped(lines, raw, width, ReviewLineStyle::Body);
                }
            }
            ReviewBlock::Labeled { label, value } => {
                let label = visible_text(label.trim());
                let value = visible_text(value.trim());
                let combined = if label.is_empty() {
                    value
                } else {
                    format!("{label}  {value}")
                };
                for (index, wrapped) in theme::wrap_words(&combined, width).into_iter().enumerate()
                {
                    let label_end =
                        (index == 0 && !label.is_empty() && wrapped.starts_with(&label))
                            .then_some(label.len());
                    lines.push(ReviewLine {
                        text: wrapped,
                        style: if label_end.is_some() {
                            ReviewLineStyle::Labeled
                        } else {
                            ReviewLineStyle::Body
                        },
                        label_end,
                    });
                }
            }
            ReviewBlock::Bullet(text) => {
                let indent = "  ";
                let bullet_width = 2usize;
                let content_width = width.saturating_sub(bullet_width).max(1);
                for (index, wrapped) in theme::wrap_words(text, content_width)
                    .into_iter()
                    .enumerate()
                {
                    let prefix = if index == 0 { "• " } else { indent };
                    lines.push(ReviewLine {
                        text: format!("{prefix}{wrapped}"),
                        style: ReviewLineStyle::Body,
                        label_end: None,
                    });
                }
            }
            ReviewBlock::Note(text) => {
                Self::push_wrapped(lines, text, width, ReviewLineStyle::Muted);
            }
            ReviewBlock::Action { prefix, key, label } => {
                let action = ReviewAction {
                    prefix: Some(prefix.clone()),
                    key: key.clone(),
                    label: label.clone(),
                    intent: None,
                    inline: false,
                };
                Self::push_wrapped(lines, &action.text(), width, ReviewLineStyle::Action);
            }
        }
    }

    /// Wrapped section content without the pinned next-action row.
    pub(crate) fn wrapped_lines(&self, width: usize) -> Vec<ReviewLine> {
        let width = width.max(1);
        let mut lines = Vec::new();
        if self.sections.is_empty() {
            Self::push_wrapped(
                &mut lines,
                "No request, reply, or observed work is available for this run.",
                width,
                ReviewLineStyle::Muted,
            );
            return lines;
        }
        for section in &self.sections {
            if !lines.is_empty() {
                lines.push(ReviewLine {
                    text: String::new(),
                    style: ReviewLineStyle::Body,
                    label_end: None,
                });
            }
            Self::push_wrapped(
                &mut lines,
                section.kind.heading(),
                width,
                ReviewLineStyle::Heading,
            );
            for block in &section.blocks {
                Self::push_block(&mut lines, block, width);
            }
        }
        lines
    }

    fn pinned_lines(&self, width: usize) -> Vec<ReviewLine> {
        let width = width.max(1);
        let Some(action) = self.next_action.as_ref().filter(|action| !action.inline) else {
            return Vec::new();
        };
        let label = "Next";
        let text = format!("{label}  {}", action.text());
        let mut lines = Vec::new();
        for (index, wrapped) in theme::wrap_words(&text, width).into_iter().enumerate() {
            let label_end = (index == 0 && wrapped.starts_with(label)).then_some(label.len());
            lines.push(ReviewLine {
                text: wrapped,
                style: if label_end.is_some() {
                    ReviewLineStyle::Labeled
                } else {
                    ReviewLineStyle::Body
                },
                label_end,
            });
        }
        lines
    }

    #[allow(dead_code)] // Used by focused tests and split-pane callers.
    pub(crate) fn next_action_line(&self, width: usize) -> Option<String> {
        self.pinned_lines(width)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join(" ")
            .into()
    }

    /// Draw the Review content and pinned next action into `area` without a
    /// surrounding border/panel so both full-screen and split-pane callers can
    /// reuse the same layout. Returns the effective scroll and limit.
    pub(crate) fn draw(&self, frame: &mut Frame, area: Rect, scroll: usize) -> ReviewRender {
        let width = usize::from(area.width).max(1);
        let content = self.wrapped_lines(width);
        let pinned = self.pinned_lines(width);
        let height = usize::from(area.height);
        let pinned_height = if height > 1 {
            pinned.len().min(height.saturating_sub(1))
        } else {
            0
        };
        let visible_height = height.saturating_sub(pinned_height);
        let scroll_limit = content.len().saturating_sub(visible_height);
        let scroll = scroll.min(scroll_limit);
        let visible = content
            .iter()
            .skip(scroll)
            .take(visible_height)
            .map(styled_line)
            .collect::<Vec<_>>();
        let content_area = Rect::new(
            area.x,
            area.y,
            area.width,
            u16::try_from(visible_height).unwrap_or(area.height),
        );
        frame.render_widget(Paragraph::new(visible), content_area);
        if pinned_height > 0 {
            let pinned_area = Rect::new(
                area.x,
                area.y + u16::try_from(visible_height).unwrap_or(0),
                area.width,
                u16::try_from(pinned_height).unwrap_or(0),
            );
            let lines = pinned
                .iter()
                .take(pinned_height)
                .map(styled_line)
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines), pinned_area);
        }
        ReviewRender {
            scroll,
            scroll_limit,
            content_lines: content.len(),
            visible_lines: visible_height,
            pinned_lines: pinned_height,
        }
    }

    #[allow(dead_code)] // Used by focused tests and split-pane callers.
    pub(crate) fn scroll_limit(&self, width: u16, height: u16) -> usize {
        let width = usize::from(width).max(1);
        let height = usize::from(height);
        let content = self.wrapped_lines(width).len();
        let pinned = self.pinned_lines(width).len();
        let pinned_height = if height > 1 {
            pinned.min(height.saturating_sub(1))
        } else {
            0
        };
        content.saturating_sub(height.saturating_sub(pinned_height))
    }
}

fn styled_line(line: &ReviewLine) -> Line<'static> {
    match line.style {
        ReviewLineStyle::Heading => Line::styled(
            line.text.clone(),
            theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
        ),
        ReviewLineStyle::Muted => Line::styled(line.text.clone(), theme::muted()),
        ReviewLineStyle::Action => Line::styled(
            line.text.clone(),
            theme::foreground(theme::palette().primary).add_modifier(Modifier::BOLD),
        ),
        ReviewLineStyle::Labeled => {
            if let Some(end) = line.label_end {
                let (label, value) = line.text.split_at(end);
                Line::from(vec![
                    Span::styled(label.to_owned(), crate::label_style()),
                    Span::raw(value.to_owned()),
                ])
            } else {
                Line::from(line.text.clone())
            }
        }
        ReviewLineStyle::Body => Line::from(line.text.clone()),
    }
}

/// Convenience helper used by environment/integration tests.
#[allow(dead_code)]
pub(crate) fn render_lines(view: &ReviewView, width: usize) -> Vec<String> {
    let mut lines = view
        .wrapped_lines(width)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>();
    if let Some(next) = view.next_action_line(width) {
        lines.push(String::new());
        lines.push(next);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::super::{HistorySelection, HistoryView, SessionView, Workspace};
    use super::*;
    use crate::outcome::ObservedOutcome;
    use crate::outcome::review_outcome;
    use crate::workbench::{
        ConversationAccess, ConversationPage, ConversationPart, ConversationPartKind,
        ConversationPartState, ReplyFinality,
    };
    use crate::{HomeEvidence, RecordedSession, ReviewVersion, WorkAnchor};
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::CellWidth;
    use std::sync::mpsc;

    fn session(state: &str, title: &str) -> RecordedSession {
        let mut row = RecordedSession {
            harness_id: "harness.example.review".into(),
            provider_display_name: Some("Example".into()),
            session_id: "ses-review".into(),
            worker_id: None,
            task_title: Some(title.into()),
            native_context: None,
            project_path: None,
            project_origin: None,
            updated_at_unix_ns: 1_800_000_000_000_000_000,
            snapshot_id: 9.into(),
            state: Some(state.into()),
            reason: None,
            turn_id: None,
            worker_failures: Vec::new(),
            worker_failures_truncated: false,
            parent_session_id: None,
            relationship_kind: None,
            review_version: ReviewVersion {
                receipt_sequence: 1,
                retained_observations: 1,
            },
            reviewed: false,
            review_status_known: true,
            pending_status_known: true,
            history_identity: None,
            pending_requests: Vec::new(),
            home_evidence: HomeEvidence::default(),
        };
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: vec!["Updated src/checkout.rs".into(), "12,345 tokens".into()],
            checks: vec!["cargo test passed".into()],
            git: vec!["main · 2 commits ahead".into()],
            failures: Vec::new(),
        }));
        row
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
            timestamp: 1_800_000_000_000_000_000,
            finality,
            excerpt: text.map(str::to_owned),
            state,
        }
    }

    fn access(granted: bool, can_grant: bool) -> ConversationAccess {
        ConversationAccess {
            source_id: "harness.example.review".into(),
            content_kind: "example.assistant_text".into(),
            source_label: "Example".into(),
            permits: "Shows visible text only".into(),
            revoke_hint: "agenturm content revoke --kind example.assistant_text --source-id harness.example.review".into(),
            grant_hint: if can_grant {
                "agenturm content grant --kind example.assistant_text --source-id harness.example.review".into()
            } else {
                String::new()
            },
            can_grant,
            granted,
        }
    }

    fn page(
        request: Option<&str>,
        instruction: Option<&str>,
        reply: Option<ConversationPart>,
        access: Option<ConversationAccess>,
    ) -> ConversationPage {
        ConversationPage {
            anchor: WorkAnchor {
                source: "harness.example.review".into(),
                session: "ses-review".into(),
                worker: None,
                turn: None,
            },
            snapshot_id: 9.into(),
            request_generation: 1,
            history_identity: None,
            access,
            request: request.map(|text| {
                part(
                    ConversationPartKind::Request,
                    "request-1",
                    Some(text),
                    ConversationPartState::Available,
                    None,
                )
            }),
            latest_instruction: instruction.map(|text| {
                part(
                    ConversationPartKind::LatestInstruction,
                    "instruction-1",
                    Some(text),
                    ConversationPartState::Available,
                    None,
                )
            }),
            pending_question: None,
            reply: reply.clone(),
            reply_entry: reply
                .filter(|reply| {
                    reply.state == ConversationPartState::Available && reply.excerpt.is_some()
                })
                .map(|reply| crate::ReplyEntry {
                    anchor: WorkAnchor {
                        source: "harness.example.review".into(),
                        session: "ses-review".into(),
                        worker: None,
                        turn: Some("turn-1".into()),
                    },
                    event_id: reply.event_id,
                    revision: reply.revision,
                    timestamp: reply.timestamp,
                    snapshot_id: Some(9.into()),
                    history_identity: None,
                    finality: reply.finality.unwrap_or(ReplyFinality::Complete),
                }),
            truncated: false,
            notice: None,
        }
    }

    fn render(view: &ReviewView, width: u16, height: u16, scroll: usize) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                view.draw(frame, frame.area(), scroll);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn reading_order_hides_empty_sections_and_filters_metadata_noise() {
        let row = session("completed", "Review checkout retry");
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some("Reviewed the retry path and added coverage.\n\nAll checkout checks pass."),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let page = page(
            Some("Review the checkout retry path for dropped refunds."),
            Some("Focus on the timeout branch."),
            Some(reply),
            Some(access(true, false)),
        );
        let outcome = review_outcome(&row, Some(&page));
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: true,
                ..Default::default()
            },
        );
        let output = render(&view, 120, 36, 0);
        let request = output.find("REQUEST").unwrap();
        let follow = output.find("FOLLOW-UP").unwrap();
        let reported = output.find("AGENT REPORTED").unwrap();
        let observed = output.find("OBSERVED WORK").unwrap();
        assert!(
            request < follow && follow < reported && reported < observed,
            "{output}"
        );
        assert!(!output.contains("NEEDS ATTENTION"), "{output}");
        assert!(output.contains("Updated src/checkout.rs"), "{output}");
        assert!(output.contains("cargo test passed"), "{output}");
        assert!(output.contains("main · 2 commits ahead"), "{output}");
        assert!(!output.contains("12,345 tokens"), "{output}");
        assert!(!output.contains("harness."), "{output}");
        assert!(!output.contains("agenturm content"), "{output}");
        assert!(!output.contains("--source-id"), "{output}");
        assert!(!output.contains("Permits"), "{output}");
        assert!(
            output.contains("Next") && output.contains("Read agent reply"),
            "{output}"
        );
    }

    #[test]
    fn duplicate_follow_up_and_empty_sections_are_hidden() {
        let row = session("completed", "Review checkout retry");
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some("Done."),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let page = page(
            Some("Run the focused tests"),
            Some("Run   the focused tests"),
            Some(reply),
            Some(access(true, false)),
        );
        let outcome = review_outcome(&row, Some(&page));
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: true,
                ..Default::default()
            },
        );
        let output = render(&view, 80, 24, 0);
        assert!(!output.contains("FOLLOW-UP"), "{output}");
        assert!(!output.contains("NEEDS ATTENTION"), "{output}");
        assert!(!output.contains("No reply"), "{output}");
    }

    #[test]
    fn permission_hidden_reply_is_concise_action_without_private_body_or_cli() {
        let row = session("completed", "Review checkout retry");
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some("PRIVATE_REPLY_CANARY must never render"),
            ConversationPartState::PermissionRequired("approval required".into()),
            Some(ReplyFinality::Complete),
        );
        let page = page(
            Some("Review the checkout retry path."),
            None,
            Some(reply),
            Some(access(false, true)),
        );
        let outcome = review_outcome(&row, Some(&page));
        assert!(outcome.shows_enable_replies());
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: false,
                ..Default::default()
            },
        );
        for (width, height) in [(160, 45), (120, 36), (80, 24), (60, 18)] {
            let output = render(&view, width, height, 0);
            assert!(
                output.contains("Agent reply hidden"),
                "{width}x{height}:\n{output}"
            );
            assert!(
                output.contains("a Enable replies"),
                "{width}x{height}:\n{output}"
            );
            assert!(
                !output.contains("PRIVATE_REPLY_CANARY"),
                "{width}x{height}:\n{output}"
            );
            assert!(!output.contains("harness."), "{width}x{height}:\n{output}");
            assert!(
                !output.contains("agenturm content"),
                "{width}x{height}:\n{output}"
            );
            assert!(
                !output.contains("--source-id"),
                "{width}x{height}:\n{output}"
            );
            assert!(!output.contains("Permits"), "{width}x{height}:\n{output}");
            assert!(
                !output.contains("Agent reported\n"),
                "{width}x{height}:\n{output}"
            );
        }
    }

    #[test]
    fn long_reply_wraps_unicode_and_marks_truncated_excerpt() {
        let row = session("completed", "Review checkout retry");
        let notice = "[Truncated excerpt: first 8.0 KiB of 9.6 KiB; preview limit 8 KiB, source limit 16 KiB. Open Activity for the recorded source record.]";
        let long_reply = format!(
            "{notice}\n\nUnicode 界 e\u{301} café 🚀 {}\n\nSecond paragraph ends with REPORT_TAIL_MARKER.",
            "wrapped words without loss ".repeat(24)
        );
        let reply = part(
            ConversationPartKind::Reply,
            "reply-long",
            Some(&long_reply),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let page = page(
            Some("What changed?"),
            None,
            Some(reply),
            Some(access(true, false)),
        );
        let outcome = review_outcome(&row, Some(&page));
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: true,
                ..Default::default()
            },
        );
        let lines = view.wrapped_lines(80);
        for line in &lines {
            assert!(
                usize::from(line.text.as_str().cell_width()) <= 80,
                "line exceeds width: {:?}",
                line.text
            );
        }
        let full = render_lines(&view, 80).join("\n");
        assert!(full.contains("Reply excerpt is truncated"), "{full}");
        assert!(
            full.contains("Unicode") && full.contains("café") && full.contains("🚀"),
            "{full}"
        );
        assert!(full.contains("REPORT_TAIL_MARKER"), "{full}");
        assert!(!full.contains("16 KiB"), "{full}");
        for (width, height) in [(160, 45), (120, 36), (80, 24), (60, 18)] {
            let output = render(&view, width, height, 0);
            for line in output.lines() {
                assert!(
                    usize::from(line.trim_end().cell_width()) <= usize::from(width),
                    "{width}x{height} line too wide: {line:?}"
                );
            }
        }
        let tail = render(&view, 80, 24, 200);
        assert!(
            tail.contains("REPORT_TAIL_MARKER") || tail.contains("Next"),
            "{tail}"
        );
    }

    #[test]
    fn observed_work_caps_with_omission_marker_and_attention_lists_unresolved_issue() {
        let mut row = session("failed", "Fix failing checkout test");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: (0..10)
                .map(|index| format!("Changed file {index}.rs"))
                .collect(),
            checks: vec!["cargo test failed".into()],
            git: vec!["main".into()],
            failures: vec!["cargo test failed".into()],
        }));
        row.reason = Some("checkout test still fails".into());
        let page = page(
            Some("Fix the failing checkout retry test."),
            None,
            None,
            None,
        );
        let outcome = review_outcome(&row, Some(&page));
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: false,
                ..Default::default()
            },
        );
        let output = render(&view, 120, 36, 0);
        let observed = output.find("OBSERVED WORK").unwrap();
        let attention = output.find("NEEDS ATTENTION").unwrap();
        assert!(observed < attention, "{output}");
        assert!(
            output.contains("…") && output.contains("more observed"),
            "{output}"
        );
        assert!(
            output.contains("checkout test still fails") || output.contains("cargo test failed"),
            "{output}"
        );
        // Failed evidence is only rendered once, under Needs attention.
        assert_eq!(output.matches("cargo test failed").count(), 1, "{output}");
        assert!(output.contains("Next"), "{output}");
    }

    #[test]
    fn next_action_prefers_contextual_enter_evidence_for_attention_and_uses_only_valid_keys() {
        let mut row = session("failed", "Fix failing checkout test");
        row.reason = Some("test failed".into());
        let page = page(Some("Fix the failing test."), None, None, None);
        let outcome = review_outcome(&row, Some(&page));
        let action = OverviewAction {
            key: "Enter",
            label: "Open Activity · failed operation",
            target: crate::OverviewActionTarget {
                kind: crate::OverviewActionTargetKind::Incident,
                source_id: "harness.example.review".into(),
                session_id: "ses-review".into(),
                worker_id: None,
                turn_id: None,
                operation_id: None,
                event_id: "event".into(),
                revision: 0,
                snapshot_id: Some(9.into()),
                observed_at_unix_ns: None,
                occurrence: None,
                operation_label: None,
                cause_label: None,
            },
            locality: crate::OverviewActionLocality::LocalMetadata,
            local_reason: None,
        };
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: false,
                contextual_action: Some(&action),
                ..Default::default()
            },
        );
        let output = render(&view, 120, 36, 0);
        assert!(
            flat(&output).contains("Next Enter Open Activity · failed operation"),
            "{output}"
        );
        assert!(!output.contains("harness."), "{output}");
        assert!(!output.contains("source_id"), "{output}");
    }

    #[test]
    fn wrapped_view_handles_wide_and_compact_split_widths() {
        let row = session("completed", "Review checkout retry");
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some(&format!(
                "{} TAIL_SENTINEL",
                "A long readable answer with 界 and café that wraps cleanly. ".repeat(20)
            )),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let page = page(
            Some("Explain the parser behavior in detail for the entire retry path."),
            None,
            Some(reply),
            Some(access(true, false)),
        );
        let outcome = review_outcome(&row, Some(&page));
        let view = ReviewView::build(
            &outcome,
            &ReviewContext {
                reply_readable: true,
                ..Default::default()
            },
        );
        for width in [48u16, 56, 60, 80, 120, 160] {
            let lines = view.wrapped_lines(width.into());
            for line in &lines {
                assert!(
                    usize::from(line.text.as_str().cell_width()) <= usize::from(width),
                    "width {width}: {:?}",
                    line.text
                );
            }
        }
    }

    fn workspace_fixture(row: RecordedSession, conversation: ConversationPage) -> Workspace {
        let mut workspace = Workspace::new();
        workspace
            .agents
            .update(super::super::tests::catalog(vec![row.clone()]));
        let mut history_page = super::super::tests::session_history_page(&["Session overview"]);
        history_page.snapshot.history_snapshot_id = row.snapshot_id;
        let mut view = HistoryView::new(
            HistorySelection::Session(row, SessionView::Overview),
            history_page,
        );
        let reply_available = conversation.pending_question.is_none()
            && conversation.reply.as_ref().is_some_and(|reply| {
                reply.state == ConversationPartState::Available && reply.excerpt.is_some()
            })
            && conversation.reply_entry.is_some();
        view.page
            .ui
            .set_overview_conversation(Vec::new(), reply_available);
        workspace.history.push(view);
        workspace.conversation = Some(conversation);
        workspace
    }

    fn screen(workspace: &mut Workspace, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| super::super::draw_workspace(frame, workspace))
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn full_review_fixture() -> Workspace {
        let mut row = session("completed", "Review checkout retry");
        row.home_evidence.observed = Some(Box::new(ObservedOutcome {
            changes: std::iter::once("12,345 tokens".into())
                .chain((0..9).map(|index| format!("Changed file {index}.rs")))
                .collect(),
            checks: vec!["cargo test passed".into()],
            git: vec!["main · 2 commits ahead".into()],
            failures: vec!["cargo test failed".into()],
        }));
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some(
                "[Truncated excerpt: first 8.0 KiB of 9.6 KiB; preview limit 8 KiB, source limit 16 KiB. Open Activity for the recorded source record.]\n\nReviewed the retry path with 界 café 🚀 and added regression coverage.",
            ),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let conversation = page(
            Some("Review the checkout retry path for dropped refunds."),
            Some("Focus on the timeout branch."),
            Some(reply),
            Some(access(true, false)),
        );
        workspace_fixture(row, conversation)
    }

    #[test]
    fn workspace_review_testbackend_hierarchy_wrap_omission_and_next_action_at_review_sizes() {
        for (width, height) in [(160u16, 45u16), (120, 36), (80, 24), (60, 18)] {
            let mut workspace = full_review_fixture();
            let (sender, _requests) = mpsc::channel();
            let top = screen(&mut workspace, width, height);
            assert!(top.contains("REQUEST"), "{width}x{height}:\n{top}");
            assert!(top.contains("FOLLOW-UP"), "{width}x{height}:\n{top}");
            assert!(top.contains("AGENT REPORTED"), "{width}x{height}:\n{top}");
            assert!(
                top.contains("Review the checkout retry path"),
                "{width}x{height}:\n{top}"
            );
            assert!(
                top.contains("Focus on the timeout branch"),
                "{width}x{height}:\n{top}"
            );
            let request = top.find("REQUEST").unwrap();
            let follow = top.find("FOLLOW-UP").unwrap();
            let reported = top.find("AGENT REPORTED").unwrap();
            assert!(
                request < follow && follow < reported,
                "{width}x{height}:\n{top}"
            );
            assert!(top.contains("Next"), "{width}x{height}:\n{top}");
            assert!(
                top.contains("Inspect failed evidence") || top.contains("Read agent reply"),
                "{width}x{height}:\n{top}"
            );
            for forbidden in [
                "harness.",
                "agenturm content",
                "--source-id",
                "12,345",
                "tokens",
                "Permits",
                "Session overview",
            ] {
                assert!(
                    !top.contains(forbidden),
                    "{width}x{height} leaked {forbidden:?}:\n{top}"
                );
            }
            for line in top.lines() {
                let line = line.trim_end();
                assert!(
                    usize::from(line.cell_width()) <= usize::from(width),
                    "{width}x{height} line too wide: {line:?}"
                );
            }

            let mut all = top.clone();
            let mut previous = top;
            for _ in 0..12 {
                super::super::tests::press(&mut workspace, &sender, KeyCode::PageDown);
                let frame = screen(&mut workspace, width, height);
                if frame == previous {
                    break;
                }
                all.push('\n');
                all.push_str(&frame);
                previous = frame;
            }
            assert!(
                all.contains("Reply excerpt is truncated"),
                "{width}x{height} omission marker missing:\n{all}"
            );
            assert!(
                all.contains("… ") && all.contains("more observed"),
                "{width}x{height} observed omission marker missing:\n{all}"
            );
            assert!(all.contains("OBSERVED WORK"), "{width}x{height}:\n{all}");
            assert!(all.contains("NEEDS ATTENTION"), "{width}x{height}:\n{all}");
            assert!(
                all.contains("cargo test failed"),
                "{width}x{height}:\n{all}"
            );
            assert!(
                all.contains("cargo test passed"),
                "{width}x{height}:\n{all}"
            );
            assert!(
                all.contains("main · 2 commits ahead"),
                "{width}x{height}:\n{all}"
            );
            let observed = all.find("OBSERVED WORK").unwrap();
            let attention = all.find("NEEDS ATTENTION").unwrap();
            assert!(
                observed < attention,
                "{width}x{height} section order:\n{all}"
            );
            assert!(
                all.contains("cargo test failed") && all.matches("cargo test failed").count() == 1,
                "{width}x{height} duplicate failure:\n{all}"
            );
            for forbidden in [
                "harness.",
                "agenturm content",
                "--source-id",
                "12,345",
                "tokens",
                "Permits",
            ] {
                assert!(
                    !all.contains(forbidden),
                    "{width}x{height} leaked {forbidden:?}:\n{all}"
                );
            }
            for line in all.lines() {
                let line = line.trim_end();
                assert!(
                    usize::from(line.cell_width()) <= usize::from(width),
                    "{width}x{height} line too wide: {line:?}"
                );
            }
        }
    }

    #[test]
    fn workspace_review_hides_empty_sections_and_keeps_most_useful_next_action() {
        for (width, height) in [(160u16, 45u16), (120, 36), (80, 24), (60, 18)] {
            let mut row = session("completed", "Answer only");
            row.home_evidence.observed = None;
            let conversation = page(Some("Explain the parser behavior."), None, None, None);
            let mut workspace = workspace_fixture(row, conversation);
            let text = screen(&mut workspace, width, height);
            assert!(text.contains("REQUEST"), "{width}x{height}:\n{text}");
            for hidden in [
                "FOLLOW-UP",
                "AGENT REPORTED",
                "OBSERVED WORK",
                "NEEDS ATTENTION",
            ] {
                assert!(
                    !text.contains(hidden),
                    "{width}x{height} empty section {hidden} appeared:\n{text}"
                );
            }
            assert!(text.contains("Next"), "{width}x{height}:\n{text}");
            assert!(text.contains("Open Activity"), "{width}x{height}:\n{text}");
        }
    }

    #[test]
    fn workspace_review_permission_action_is_concise_and_keeps_modal_handler_wired() {
        for (width, height) in [(160u16, 45u16), (120, 36), (80, 24), (60, 18)] {
            let row = session("completed", "Review checkout retry");
            let reply = part(
                ConversationPartKind::Reply,
                "reply-1",
                Some("PRIVATE_REPLY_BODY_SENTINEL"),
                ConversationPartState::PermissionRequired("approval required".into()),
                Some(ReplyFinality::Complete),
            );
            let conversation = page(
                Some("Review the checkout retry path."),
                None,
                Some(reply),
                Some(access(false, true)),
            );
            let mut workspace = workspace_fixture(row, conversation);
            let (sender, _requests) = mpsc::channel();
            let text = screen(&mut workspace, width, height);
            assert!(
                text.contains("Agent reply hidden"),
                "{width}x{height}:\n{text}"
            );
            assert!(
                text.contains("a Enable replies"),
                "{width}x{height}:\n{text}"
            );
            assert!(
                !text.contains("PRIVATE_REPLY_BODY_SENTINEL"),
                "{width}x{height}:\n{text}"
            );
            assert!(
                !text.contains("harness.example.review"),
                "{width}x{height}:\n{text}"
            );
            assert!(
                !text.contains("agenturm content"),
                "{width}x{height}:\n{text}"
            );
            assert!(!text.contains("Reply access"), "{width}x{height}:\n{text}");
            // The existing `a` handler still opens the detailed access modal.
            super::super::tests::press(&mut workspace, &sender, KeyCode::Char('a'));
            assert!(workspace.assistant_access.is_open());
            let modal = screen(&mut workspace, width, height);
            assert!(
                modal.contains("Agent reply access"),
                "{width}x{height}:\n{modal}"
            );
            assert!(
                modal.contains("harness.example.review"),
                "{width}x{height}:\n{modal}"
            );
            super::super::tests::press(&mut workspace, &sender, KeyCode::Esc);
            assert!(!workspace.assistant_access.is_open());
            // Reply reader shortcut is absent/denied while unauthorized.
            let before = workspace.pending.is_some();
            super::super::tests::press(&mut workspace, &sender, KeyCode::Char('r'));
            assert_eq!(workspace.pending.is_some(), before);
        }
    }

    #[test]
    fn workspace_review_page_keys_scroll_and_resize_preserves_selection_and_scroll() {
        let long_reply = format!(
            "{}\n\nTAIL_REVIEW_SENTINEL",
            (0..40)
                .map(|index| format!(
                    "Paragraph {index:02} explains the retry path in readable prose."
                ))
                .collect::<Vec<_>>()
                .join("\n\n")
        );
        let row = session("completed", "Long reply review");
        let reply = part(
            ConversationPartKind::Reply,
            "reply-1",
            Some(&long_reply),
            ConversationPartState::Available,
            Some(ReplyFinality::Complete),
        );
        let conversation = page(
            Some("Explain the retry path."),
            None,
            Some(reply),
            Some(access(true, false)),
        );
        let mut workspace = workspace_fixture(row, conversation);
        let (sender, _requests) = mpsc::channel();
        let _ = screen(&mut workspace, 80, 24);
        assert_eq!(workspace.history[0].page.ui.scroll, 0);
        super::super::tests::press(&mut workspace, &sender, KeyCode::PageDown);
        let after_page = workspace.history[0].page.ui.scroll;
        assert!(after_page > 0, "PageDown scrolls Review");
        super::super::tests::press(&mut workspace, &sender, KeyCode::PageUp);
        assert_eq!(workspace.history[0].page.ui.scroll, 0, "PageUp returns");
        super::super::tests::press(&mut workspace, &sender, KeyCode::Down);
        assert_eq!(workspace.history[0].page.ui.scroll, 1);
        super::super::tests::press(&mut workspace, &sender, KeyCode::Down);
        assert_eq!(workspace.history[0].page.ui.scroll, 2);
        super::super::tests::press(&mut workspace, &sender, KeyCode::Up);
        assert_eq!(workspace.history[0].page.ui.scroll, 1);
        // Resizing keeps the selected session and reading position (when still
        // within the new height) instead of resetting to the top.
        let selected_before = match workspace.history[0].selection.clone() {
            HistorySelection::Session(row, SessionView::Overview) => row.session_id,
            _ => panic!("overview selection"),
        };
        super::super::tests::press(&mut workspace, &sender, KeyCode::End);
        let end_scroll = workspace.history[0].page.ui.scroll;
        assert!(end_scroll > 1);
        super::super::tests::press(&mut workspace, &sender, KeyCode::PageUp);
        let mid = workspace.history[0].page.ui.scroll;
        assert!(mid > 0 && mid <= end_scroll);
        let _ = screen(&mut workspace, 120, 36);
        assert_eq!(workspace.history[0].page.ui.scroll, mid);
        match &workspace.history[0].selection {
            HistorySelection::Session(row, SessionView::Overview) => {
                assert_eq!(row.session_id, selected_before)
            }
            _ => panic!("selection changed on resize"),
        }
        let bottom = screen(&mut workspace, 120, 36);
        assert!(!bottom.contains("harness.example.review"), "{bottom}");
        // End reaches the tail of a long reply.
        super::super::tests::press(&mut workspace, &sender, KeyCode::End);
        let tail = screen(&mut workspace, 120, 36);
        assert!(tail.contains("TAIL_REVIEW_SENTINEL"), "{tail}");
    }

    #[test]
    fn plain_metadata_hides_hashes_ids_machine_codes_and_cli_but_keeps_facts() {
        assert_eq!(
            plain_metadata("Reported commit abc123def456"),
            Some("Reported commit".into())
        );
        assert_eq!(
            plain_metadata("Failed opencode_idle_failed"),
            Some("Failed".into())
        );
        assert_eq!(
            plain_metadata("Failed: opencode_idle_failed"),
            Some("Failed".into())
        );
        assert_eq!(plain_metadata("harness.opencode failed"), None);
        assert_eq!(
            plain_metadata("agenturm content grant --source-id harness.example"),
            None
        );
        assert_eq!(
            plain_metadata("Updated src/refund.rs"),
            Some("Updated src/refund.rs".into())
        );
        assert_eq!(
            plain_metadata("Generated effaced notes"),
            Some("Generated effaced notes".into())
        );
    }
}
