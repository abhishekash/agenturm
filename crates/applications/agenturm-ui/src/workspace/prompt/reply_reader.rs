//! Focused state for expanding one visible agent reply in the shared reader.
//!
//! The workspace keeps only a small selected-reply request token and, once a
//! separately authorized reply body arrives, one [`PromptScreen`] with the
//! existing readable wrapping, focus and scrolling behavior. Closing, changing
//! worker/session selection, denial and revocation all drop the body; a late
//! delivery for an earlier request cannot open a screen.

use super::PromptScreen;
use crate::workbench::{PromptReceiver, WorkAnchor};
use agenturm_kernel::ReadSnapshot;
use crossterm::event::KeyCode;
use ratatui::Frame;
use std::sync::mpsc;
use std::time::Instant;

/// Exact identity of one visible assistant reply selected for full reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplyIdentity {
    pub(crate) anchor: WorkAnchor,
    pub(crate) message_id: String,
    pub(crate) revision: u32,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) history_identity: Option<String>,
}

impl ReplyIdentity {
    /// Whether this reply still belongs to the displayed selection. Worker and
    /// session changes always differ; a caller that selects an exact turn must
    /// match that turn as well.
    pub(crate) fn selection_matches(&self, selection: &WorkAnchor) -> bool {
        self.anchor.source == selection.source
            && self.anchor.session == selection.session
            && self.anchor.worker == selection.worker
            && selection
                .turn
                .as_ref()
                .is_none_or(|turn| self.anchor.turn.as_ref() == Some(turn))
    }
}

/// Opaque request token fencing late reply deliveries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReplyToken(u64);

/// The active reply reader plus the request token that authorized it.
pub(crate) struct ReplyReader {
    identity: ReplyIdentity,
    token: ReplyToken,
    screen: PromptScreen,
}

impl ReplyReader {
    pub(crate) fn identity(&self) -> &ReplyIdentity {
        &self.identity
    }
}

/// State returned when a reply reader closes or is cleared. The caller can
/// keep its original selection and acknowledge the protected delivery guard.
pub(crate) struct ReplyClosed {
    pub(crate) identity: ReplyIdentity,
    pub(crate) acknowledge: Option<mpsc::Sender<()>>,
}

impl ReplyClosed {
    pub(crate) fn into_identity(self) -> ReplyIdentity {
        self.identity
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplyOpenError {
    /// No reply request is waiting for this delivery.
    NotRequested,
    /// A later request, close, revocation or selection change superseded it.
    Superseded,
    /// The delivery identity differs from the exact requested reply.
    IdentityMismatch,
}

/// What one key did in the reply reader.
pub(crate) enum ReplyInput {
    Handled,
    Close(ReplyClosed),
}

/// Small reader state the workspace owns for one selected agent reply.
#[derive(Default)]
pub(crate) struct ReplyReaderState {
    open: Option<ReplyReader>,
    pending: Option<(ReplyToken, ReplyIdentity)>,
    generation: u64,
}

impl ReplyReaderState {
    /// Begin one scoped read for the selected visible reply, dropping any
    /// previous request or body so a new turn can never show an old reply.
    pub(crate) fn request(&mut self, identity: ReplyIdentity) -> ReplyToken {
        self.open = None;
        self.generation = self.generation.wrapping_add(1);
        let token = ReplyToken(self.generation);
        self.pending = Some((token, identity));
        token
    }

    /// Accept a reply body only for the still-current request and exact
    /// identity. Stale or mismatched text is dropped without replacing state.
    pub(crate) fn open(
        &mut self,
        token: ReplyToken,
        identity: &ReplyIdentity,
        text: String,
        receiver: PromptReceiver,
        now: Instant,
    ) -> Result<(), ReplyOpenError> {
        let Some((pending_token, pending_identity)) = self.pending.as_ref() else {
            return Err(ReplyOpenError::NotRequested);
        };
        if *pending_token != token {
            return Err(ReplyOpenError::Superseded);
        }
        if pending_identity != identity {
            return Err(ReplyOpenError::IdentityMismatch);
        }
        self.pending = None;
        let screen = PromptScreen::new_agent_reply(text, receiver, now);
        self.open = Some(ReplyReader {
            identity: identity.clone(),
            token,
            screen,
        });
        Ok(())
    }

    /// A denied or unavailable read clears both a pending request and an open
    /// body carrying that token without retaining any status text from the
    /// refusal. A stale denial for an earlier token leaves newer state alone.
    pub(crate) fn deny(&mut self, token: ReplyToken) -> bool {
        let pending_matches = self
            .pending
            .as_ref()
            .is_some_and(|(pending, _)| *pending == token);
        let open_matches = self
            .open
            .as_ref()
            .is_some_and(|reader| reader.token == token);
        if !pending_matches && !open_matches {
            return false;
        }
        self.pending = None;
        if open_matches {
            self.open = None;
        }
        self.generation = self.generation.wrapping_add(1);
        true
    }

    pub(crate) fn selection_changed(&mut self, selection: &WorkAnchor) -> Option<ReplyClosed> {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, identity)| !identity.selection_matches(selection))
        {
            self.pending = None;
            self.generation = self.generation.wrapping_add(1);
        }
        if self
            .open
            .as_ref()
            .is_some_and(|reader| !reader.identity.selection_matches(selection))
        {
            self.close()
        } else {
            None
        }
    }

    /// Revocation or source replacement drops both the visible body and any
    /// pending request so a late delivery cannot paint old content.
    pub(crate) fn revoke(&mut self) -> Option<ReplyClosed> {
        self.close()
    }

    /// Close the reader and return the exact identity it was showing.
    pub(crate) fn close(&mut self) -> Option<ReplyClosed> {
        self.pending = None;
        self.generation = self.generation.wrapping_add(1);
        let mut reader = self.open.take()?;
        let acknowledge = reader.screen.acknowledge.take();
        Some(ReplyClosed {
            identity: reader.identity,
            acknowledge,
        })
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(crate) fn identity(&self) -> Option<&ReplyIdentity> {
        self.open.as_ref().map(|reader| &reader.identity)
    }

    pub(crate) fn pending_identity(&self) -> Option<&ReplyIdentity> {
        self.pending.as_ref().map(|(_, identity)| identity)
    }

    pub(crate) fn screen(&self) -> Option<&PromptScreen> {
        self.open.as_ref().map(|reader| &reader.screen)
    }

    pub(crate) fn screen_mut(&mut self) -> Option<&mut PromptScreen> {
        self.open.as_mut().map(|reader| &mut reader.screen)
    }

    /// Scroll, page or leave the reply reader. Escape, Left and Backspace are
    /// the persistent Back action; closing returns the caller's identity.
    pub(crate) fn key(&mut self, code: KeyCode) -> ReplyInput {
        if matches!(code, KeyCode::Esc | KeyCode::Left | KeyCode::Backspace) {
            return self.close().map_or(ReplyInput::Handled, ReplyInput::Close);
        }
        if let Some(reader) = self.open.as_mut() {
            reader.screen.key(code);
        }
        ReplyInput::Handled
    }

    /// Draw the active reply full-screen over the terminal. With no active
    /// reply nothing is painted and no stale body remains.
    pub(crate) fn draw(&mut self, frame: &mut Frame) {
        if let Some(reader) = self.open.as_mut() {
            reader.screen.draw(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::{PromptKind, prompt_channel};
    use ratatui::buffer::CellWidth;
    use ratatui::{Terminal, backend::TestBackend};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn anchor(worker: &str, turn: &str) -> WorkAnchor {
        WorkAnchor {
            source: "harness.fixture".into(),
            session: "session-1".into(),
            worker: Some(worker.into()),
            turn: Some(turn.into()),
        }
    }

    fn identity(message: &str) -> ReplyIdentity {
        ReplyIdentity {
            anchor: anchor("worker-a", "turn-2"),
            message_id: message.into(),
            revision: 1,
            snapshot_id: Some(7.into()),
            history_identity: Some("history-1".into()),
        }
    }

    fn frame(state: &mut ReplyReaderState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let buffer = terminal.draw(|frame| state.draw(frame)).unwrap().buffer;
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn prose() -> String {
        let mut value = (0..40)
            .map(|index| {
                format!(
                    "Line {index:02} explains the parser change in Unicode-safe prose 界 e\u{301} café 🚀 without truncating words."
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        value.push_str(" TAIL_SENTINEL");
        value
    }

    fn reply_text() -> String {
        format!(
            "{}\n\n```rust\n    let literal = \"café 界\";\n    let long_code_line = \"{}\";\n```\nFinal paragraph.",
            prose(),
            "x".repeat(120)
        )
    }

    #[test]
    fn agent_reply_reader_wraps_once_preserves_code_and_round_trips_at_review_sizes() {
        let identity = identity("reply-1");
        let start = Instant::now();
        let mut state = ReplyReaderState::default();
        let token = state.request(identity.clone());
        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        let text = reply_text();
        assert_eq!(
            state.open(token, &identity, text.clone(), receiver, start),
            Ok(())
        );
        assert!(state.is_open());
        assert_eq!(state.identity(), Some(&identity));
        assert_eq!(state.pending_identity(), None);
        assert!(state.screen().unwrap().expires_at().is_none());
        assert!(
            !state
                .screen()
                .unwrap()
                .expired(start + Duration::from_secs(60))
        );
        assert!(!state.screen().unwrap().original());
        // Build the layout once at a normal width before inspecting rows.
        let _ = frame(&mut state, 120, 36);

        let prose = prose();
        let code_line = format!("    let long_code_line = \"{}\";", "x".repeat(120));
        {
            let body = &state.screen().unwrap().body;
            let prose_rows = body
                .lines
                .iter()
                .filter(|line| line.source == 0)
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>();
            assert!(prose_rows.len() > 1, "long prose must wrap");
            assert_eq!(
                prose_rows.concat(),
                prose,
                "prose must wrap once without dropping or duplicating characters"
            );
            assert_eq!(
                body.lines
                    .iter()
                    .filter(|line| line.text == code_line)
                    .count(),
                1,
                "fenced code keeps its original line and is not wrapped"
            );
        }

        for (width, height) in [(60, 18), (80, 24), (120, 36)] {
            state.screen_mut().unwrap().key(KeyCode::Home);
            let rendered = frame(&mut state, width, height);
            assert!(rendered.contains("Agent reply"), "{rendered}");
            assert!(rendered.contains("readable"), "{rendered}");
            assert!(
                rendered.contains("↑↓/PgUp/PgDn scroll · Esc Back"),
                "{rendered}"
            );
            assert!(
                rendered.contains("Read from this local source"),
                "{rendered}"
            );
            assert!(!rendered.contains("25s"), "{rendered}");
            assert!(!rendered.contains("Closes after"), "{rendered}");

            let interior = usize::from(width.saturating_sub(2));
            let (width_rows, code_rows) = {
                let body = &state.screen().unwrap().body;
                let width_rows = body
                    .lines
                    .iter()
                    .filter(|line| line.source == 0)
                    .map(|line| line.text.clone())
                    .collect::<Vec<_>>();
                let code_rows = body
                    .lines
                    .iter()
                    .filter(|line| line.text == code_line)
                    .count();
                (width_rows, code_rows)
            };
            assert_eq!(
                width_rows.concat(),
                prose,
                "prose wraps once at width {width}"
            );
            assert_eq!(code_rows, 1, "code keeps one row at width {width}");
            for line in &width_rows {
                assert!(
                    usize::from(line.as_str().cell_width()) <= interior,
                    "prose line must already fit width {width}: {line:?}"
                );
            }

            assert!(matches!(state.key(KeyCode::PageDown), ReplyInput::Handled));
            let after_page = state
                .screen()
                .unwrap()
                .first_visible_line()
                .unwrap()
                .to_owned();
            assert!(matches!(state.key(KeyCode::PageUp), ReplyInput::Handled));
            let before_page = state
                .screen()
                .unwrap()
                .first_visible_line()
                .unwrap()
                .to_owned();
            assert_ne!(before_page, after_page, "PageDown/PageUp move the reader");
            assert!(matches!(state.key(KeyCode::End), ReplyInput::Handled));
            let end = frame(&mut state, width, height);
            assert!(end.contains("TAIL_SENTINEL"), "{end}");
            assert!(end.contains("Final paragraph."), "{end}");
        }

        let _ = frame(&mut state, 80, 24);
        assert!(matches!(state.key(KeyCode::End), ReplyInput::Handled));
        let rendered_before_close = frame(&mut state, 80, 24);
        assert!(rendered_before_close.contains("TAIL_SENTINEL"));
        let ReplyInput::Close(closed) = state.key(KeyCode::Esc) else {
            panic!("Escape closes the reply reader");
        };
        assert_eq!(closed.identity, identity);
        assert!(closed.acknowledge.is_some());
        assert!(!state.is_open());
        assert_eq!(state.identity(), None);
        let cleared = frame(&mut state, 80, 24);
        assert!(!cleared.contains("TAIL_SENTINEL"), "{cleared}");
        assert!(!cleared.contains("Agent reply"), "{cleared}");
    }

    #[test]
    fn left_and_backspace_also_return_to_the_caller() {
        for code in [KeyCode::Left, KeyCode::Backspace] {
            let identity = identity("reply-back");
            let mut state = ReplyReaderState::default();
            let token = state.request(identity.clone());
            let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
            state
                .open(
                    token,
                    &identity,
                    "REPLY_BACK".into(),
                    receiver,
                    Instant::now(),
                )
                .unwrap();
            let ReplyInput::Close(closed) = state.key(code) else {
                panic!("{code:?} closes the reply reader");
            };
            assert_eq!(closed.identity, identity);
            assert!(!state.is_open());
            assert!(!frame(&mut state, 80, 24).contains("REPLY_BACK"));
        }
    }

    #[test]
    fn selection_change_denial_and_revocation_drop_bodies_and_fence_stale_deliveries() {
        let start = Instant::now();
        let reply_a = identity("reply-a");
        let mut state = ReplyReaderState::default();
        let token_a = state.request(reply_a.clone());
        let (_delivery_a, receiver_a) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_a,
                &reply_a,
                "PRIVATE_REPLY_A_SENTINEL".into(),
                receiver_a,
                start,
            )
            .unwrap();
        assert!(frame(&mut state, 80, 24).contains("PRIVATE_REPLY_A_SENTINEL"));

        let closed = state
            .selection_changed(&anchor("worker-b", "turn-2"))
            .expect("worker change closes the reply");
        assert_eq!(closed.identity, reply_a);
        assert!(closed.acknowledge.is_some());
        assert!(!state.is_open());
        assert!(!frame(&mut state, 80, 24).contains("PRIVATE_REPLY_A_SENTINEL"));

        // A pending request superseded by selection or revocation cannot be
        // opened by a late result and never paints its text.
        let reply_b = identity("reply-b");
        let token_b = state.request(reply_b.clone());
        state.selection_changed(&anchor("worker-a", "turn-3"));
        assert_eq!(state.pending_identity(), None);
        let (_delivery_b, receiver_b) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_b,
                &reply_b,
                "LATE_DENIED_BODY".into(),
                receiver_b,
                start
            ),
            Err(ReplyOpenError::NotRequested)
        );
        assert!(!frame(&mut state, 80, 24).contains("LATE_DENIED_BODY"));

        let reply_c = identity("reply-c");
        let token_c = state.request(reply_c.clone());
        let (_delivery_c, receiver_c) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_c,
                &reply_c,
                "REVOKED_REPLY_BODY".into(),
                receiver_c,
                start,
            )
            .unwrap();
        let revoked = state.revoke().expect("revocation closes the reply");
        assert_eq!(revoked.identity, reply_c);
        assert!(!state.is_open());
        assert!(!frame(&mut state, 80, 24).contains("REVOKED_REPLY_BODY"));

        let reply_d = identity("reply-d");
        let token_d = state.request(reply_d.clone());
        assert!(state.deny(token_d));
        assert!(!state.deny(token_d), "denial is only consumed once");
        assert_eq!(state.pending_identity(), None);
        assert!(!state.is_open());
        let (_delivery_d, receiver_d) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_d,
                &reply_d,
                "DENIED_PRIVATE_BODY".into(),
                receiver_d,
                start
            ),
            Err(ReplyOpenError::NotRequested)
        );
        assert!(!frame(&mut state, 80, 24).contains("DENIED_PRIVATE_BODY"));

        // A newer request supersedes the older token, and a mismatched
        // identity cannot consume the current request.
        let reply_e = identity("reply-e");
        let token_e = state.request(reply_e.clone());
        let reply_f = identity("reply-f");
        let token_f = state.request(reply_f.clone());
        let (_delivery_e, receiver_e) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_e,
                &reply_e,
                "SUPERSEDED_BODY".into(),
                receiver_e,
                start
            ),
            Err(ReplyOpenError::Superseded)
        );
        let (_delivery_f, receiver_f) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_f,
                &reply_e,
                "MISMATCHED_BODY".into(),
                receiver_f,
                start
            ),
            Err(ReplyOpenError::IdentityMismatch)
        );
        assert!(!state.is_open());
        assert_eq!(state.pending_identity(), Some(&reply_f));
        let (_delivery_f2, receiver_f2) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_f,
                &reply_f,
                "CURRENT_REPLY_F".into(),
                receiver_f2,
                start
            ),
            Ok(())
        );
        assert!(frame(&mut state, 80, 24).contains("CURRENT_REPLY_F"));
        assert!(!frame(&mut state, 80, 24).contains("MISMATCHED_BODY"));
        assert!(!frame(&mut state, 80, 24).contains("SUPERSEDED_BODY"));
    }

    #[test]
    fn deny_while_reply_open_clears_body_and_blocks_late_delivery() {
        let start = Instant::now();
        let reply = identity("reply-open-deny");
        let mut state = ReplyReaderState::default();
        let token = state.request(reply.clone());
        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token,
                &reply,
                "OPEN_DENIED_SENTINEL".into(),
                receiver,
                start,
            )
            .unwrap();
        assert!(frame(&mut state, 80, 24).contains("OPEN_DENIED_SENTINEL"));

        // A refusal for the token that opened the body must remove the body,
        // not just a pending request.
        assert!(state.deny(token));
        assert!(!state.deny(token), "denial is only consumed once");
        assert!(!state.is_open());
        assert_eq!(state.identity(), None);
        assert_eq!(state.pending_identity(), None);
        let cleared = frame(&mut state, 80, 24);
        assert!(!cleared.contains("OPEN_DENIED_SENTINEL"), "{cleared}");
        assert!(!cleared.contains("Agent reply"), "{cleared}");

        // Replaying the denied delivery cannot open the reader again.
        let (_replay_delivery, replay_receiver) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token,
                &reply,
                "REPLAYED_DENIED_BODY".into(),
                replay_receiver,
                start
            ),
            Err(ReplyOpenError::NotRequested)
        );
        assert!(!state.is_open());
        assert!(!frame(&mut state, 80, 24).contains("REPLAYED_DENIED_BODY"));

        // A later explicit approval opens a fresh token; a stale denial for
        // the old token must not clear the newer authorized body.
        let fresh_token = state.request(reply.clone());
        assert_ne!(fresh_token, token);
        let (_fresh_delivery, fresh_receiver) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                fresh_token,
                &reply,
                "FRESH_AUTHORIZED_SENTINEL".into(),
                fresh_receiver,
                start,
            )
            .unwrap();
        assert!(!state.deny(token), "stale denial is ignored");
        assert!(state.is_open());
        let rendered = frame(&mut state, 80, 24);
        assert!(rendered.contains("FRESH_AUTHORIZED_SENTINEL"), "{rendered}");
        assert!(!rendered.contains("OPEN_DENIED_SENTINEL"), "{rendered}");
    }

    #[test]
    fn rapid_worker_switches_source_replacement_and_back_never_resurrect_bodies() {
        let start = Instant::now();
        let mut state = ReplyReaderState::default();

        // Open worker A, switch rapidly through B and back to A while late
        // results for each request are still pending.
        let reply_a = identity("reply-a");
        let token_a = state.request(reply_a.clone());
        let (_delivery_a, receiver_a) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_a,
                &reply_a,
                "WORKER_A_PRIVATE_BODY".into(),
                receiver_a,
                start,
            )
            .unwrap();
        let mut reply_b = reply_a.clone();
        reply_b.anchor = anchor("worker-b", "turn-2");
        reply_b.message_id = "reply-b".into();
        let closed = state
            .selection_changed(&reply_b.anchor)
            .expect("switching worker closes A");
        assert_eq!(closed.identity, reply_a);
        assert!(!state.is_open());
        assert!(!frame(&mut state, 80, 24).contains("WORKER_A_PRIVATE_BODY"));

        let token_b = state.request(reply_b.clone());
        state.selection_changed(&reply_a.anchor);
        let (_delivery_b, receiver_b) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_b,
                &reply_b,
                "LATE_WORKER_B_BODY".into(),
                receiver_b,
                start
            ),
            Err(ReplyOpenError::NotRequested)
        );
        assert!(!frame(&mut state, 80, 24).contains("LATE_WORKER_B_BODY"));

        // Escape closes and invalidates the current token; a late delivery
        // and re-entry with the same selection cannot resurrect the body.
        let token_c = state.request(reply_a.clone());
        let (_delivery_c, receiver_c) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_c,
                &reply_a,
                "ESCAPED_PRIVATE_BODY".into(),
                receiver_c,
                start,
            )
            .unwrap();
        let ReplyInput::Close(closed) = state.key(KeyCode::Esc) else {
            panic!("Escape closes the reply reader");
        };
        assert_eq!(closed.identity, reply_a);
        assert!(state.pending_identity().is_none());
        let (_late_delivery, late_receiver) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_c,
                &reply_a,
                "ESCAPE_LATE_BODY".into(),
                late_receiver,
                start
            ),
            Err(ReplyOpenError::NotRequested)
        );
        state.selection_changed(&reply_a.anchor);
        assert!(!state.is_open());
        let after_escape = frame(&mut state, 80, 24);
        assert!(!after_escape.contains("ESCAPED_PRIVATE_BODY"));
        assert!(!after_escape.contains("ESCAPE_LATE_BODY"));

        // Source replacement has the same anchor but a new history identity:
        // revocation drops the old body and the old token is superseded.
        let token_old_source = state.request(reply_a.clone());
        let (_old_delivery, old_receiver) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_old_source,
                &reply_a,
                "OLD_SOURCE_BODY".into(),
                old_receiver,
                start,
            )
            .unwrap();
        let revoked = state.revoke().expect("revocation closes the body");
        assert_eq!(revoked.identity, reply_a);
        assert!(!frame(&mut state, 80, 24).contains("OLD_SOURCE_BODY"));
        let mut replaced = reply_a.clone();
        replaced.history_identity = Some("history-2".into());
        replaced.message_id = "reply-replaced".into();
        let token_new_source = state.request(replaced.clone());
        let (_old_replay, old_replay_receiver) = prompt_channel(PromptKind::AgentReply);
        assert_eq!(
            state.open(
                token_old_source,
                &reply_a,
                "OLD_SOURCE_LATE_BODY".into(),
                old_replay_receiver,
                start
            ),
            Err(ReplyOpenError::Superseded)
        );
        let (_new_delivery, new_receiver) = prompt_channel(PromptKind::AgentReply);
        state
            .open(
                token_new_source,
                &replaced,
                "NEW_SOURCE_BODY".into(),
                new_receiver,
                start,
            )
            .unwrap();
        let rendered = frame(&mut state, 80, 24);
        assert!(rendered.contains("NEW_SOURCE_BODY"), "{rendered}");
        assert!(!rendered.contains("OLD_SOURCE_BODY"), "{rendered}");
        assert!(!rendered.contains("OLD_SOURCE_LATE_BODY"), "{rendered}");
    }

    #[test]
    fn workspace_new_agent_reply_constructor_renders_readable_exact_text() {
        let start = Instant::now();
        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        let raw = "<environment_context>literal reply text</environment_context>\nAgent paragraph with 界 e\u{301} café 🚀 and```rust\nlet value = 1;\n```\nTAIL";
        let mut screen = PromptScreen::new(raw.into(), receiver, start);
        assert!(!screen.original());
        assert_eq!(screen.hidden_context(), 0);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let buffer = terminal.draw(|frame| screen.draw(frame)).unwrap().buffer;
        let rendered = buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Agent reply"), "{rendered}");
        assert!(
            rendered.contains("↑↓/PgUp/PgDn scroll · Esc Back"),
            "{rendered}"
        );
        assert!(
            rendered.contains("Read from this local source"),
            "{rendered}"
        );
        assert!(!rendered.contains("25s"), "{rendered}");
        assert!(!rendered.contains("Closes after"), "{rendered}");
        assert!(
            rendered.contains("literal reply text"),
            "the reply constructor must not strip reply text as user runtime context: {rendered}"
        );
        assert!(rendered.contains("界") && rendered.contains("café") && rendered.contains("🚀"));
        assert!(!screen.expired(start + Duration::from_secs(60)));
    }

    #[test]
    fn long_excerpt_reader_marks_truncated_and_scrolls_to_verified_ending() {
        let identity = identity("reply-long-excerpt");
        let start = Instant::now();
        let mut state = ReplyReaderState::default();
        let token = state.request(identity.clone());
        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        let opening = (0..12)
            .map(|index| format!("Beginning paragraph {index}: verified opening context."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let text = format!(
            "[Truncated excerpt: showing verified beginning and ending; the middle is omitted. 9.8 KiB full reply; preview limit 8 KiB. Open Activity for the recorded source record.]\n\n{opening}\n\n[... omission: 2.4 KiB (2450 bytes) omitted between beginning and ending ...]\n\nConclusion: Do not deploy."
        );
        assert!(text.len() <= 8 * 1024);
        state.open(token, &identity, text, receiver, start).unwrap();
        assert!(state.screen().unwrap().truncated());
        let top = frame(&mut state, 80, 24);
        assert!(top.contains("Truncated excerpt"), "{top}");
        assert!(top.contains("Beginning paragraph 0"), "{top}");
        assert!(
            top.contains("Truncated excerpt · reader limit"),
            "footer must keep excerpt incompleteness explicit: {top}"
        );
        assert!(matches!(state.key(KeyCode::End), ReplyInput::Handled));
        let end = frame(&mut state, 80, 24);
        assert!(end.contains("omission"), "{end}");
        assert!(end.contains("Do not deploy"), "{end}");
        assert!(matches!(state.key(KeyCode::Home), ReplyInput::Handled));
        let home = frame(&mut state, 80, 24);
        assert!(home.contains("Beginning paragraph 0"), "{home}");
        let ReplyInput::Close(closed) = state.key(KeyCode::Esc) else {
            panic!("Escape closes the reply reader");
        };
        assert_eq!(closed.identity, identity);
        assert!(!state.is_open());
    }

    #[test]
    fn agent_reply_reader_is_persistent_and_keeps_protected_guard_semantics() {
        let start = Instant::now();
        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        let reply = PromptScreen::new_agent_reply("Agent reply body".into(), receiver, start);
        assert!(reply.acknowledge.is_some());
        assert!(reply.expires_at().is_none());
        assert!(!reply.expired(start + Duration::from_secs(60)));
        reply.guarded_active.store(false, Ordering::Release);
        assert!(
            reply.expired(start),
            "closing the protected delivery guard invalidates the reply"
        );

        let (_user_delivery, user_receiver) = prompt_channel(PromptKind::User);
        let user = PromptScreen::new("user body".into(), user_receiver, start);
        assert!(user.acknowledge.is_none());
        assert!(user.expires_at().is_none());

        let (_mcp_delivery, mcp_receiver) = prompt_channel(PromptKind::Mcp);
        let mcp = PromptScreen::new("mcp body".into(), mcp_receiver, start);
        assert!(mcp.acknowledge.is_some());
        assert_eq!(mcp.expires_at(), Some(start + Duration::from_secs(25)));
        assert!(mcp.expired(start + Duration::from_secs(25)));
        let title_text = PromptKind::AgentReply.title();
        assert_eq!(title_text, "Agent reply");
        assert!(
            [
                PromptKind::User,
                PromptKind::Mcp,
                PromptKind::Edit,
                PromptKind::Command,
                PromptKind::Telemetry,
                PromptKind::TelemetryLog,
                PromptKind::Evaluation,
                PromptKind::Investigation,
                PromptKind::LegacyReview,
                PromptKind::LegacyFinding,
            ]
            .into_iter()
            .all(|kind| kind.title() != "Agent reply")
        );
    }
}
