//! Integrated request navigator and the private presentation of captured text.
//!
//! The navigator keeps only typed request metadata: exact source/session/worker/
//! turn identity, snapshot and history identity, and a presentation label that
//! the adapter may supply. It never parses a provider envelope. The reader is
//! a source-verified [`PromptScreen`]; user prompts stay visible until closed,
//! and the full-screen and inline readers share the same presentation.

// The shared shell dispatch in `workspace.rs`/`keymap.rs` is owned by UI-03.
// Until that integration pass lands, this module's focused tests exercise the
// navigator and reader; the anchors themselves are listed in the UI-04 lane note.
#![allow(dead_code)]

pub(crate) mod overview_presentation;
pub(crate) mod reply_reader;

use super::*;
use crate::workbench::{PromptKind, PromptReceiver, WorkAnchor};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

const DISPLAY_LIFETIME: Duration = Duration::from_secs(25);
const TAB_COLUMNS: usize = 8;

/// Python switches from the wide index to the compact chooser below 120 columns.
pub(crate) const WIDE_PROMPTS_COLUMNS: u16 = 120;

/// A presentation supplied for one captured request.
///
/// `readable` is produced by adapter normalization (a typed context-block list
/// on the wire). When an adapter does not normalize a capture, `readable` stays
/// `None` and the reader labels the readable form unavailable instead of
/// guessing at provider envelopes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptPresentation {
    original: String,
    readable: Option<String>,
    hidden_context: usize,
    truncated: bool,
}

impl PromptPresentation {
    /// Compatibility presentation for deliveries without adapter-normalized
    /// prompt metadata.
    pub(crate) fn legacy_envelopes(text: String) -> Self {
        let (readable, hidden_context) = readable_request(&text);
        Self {
            readable: Some(readable.to_owned()),
            original: text,
            hidden_context,
            truncated: false,
        }
    }

    /// Presentation for a source-verified user prompt whose adapter did not
    /// supply separate readable metadata. Only complete leading runtime
    /// context blocks are structurally identified; the original capture is
    /// always retained verbatim for the original-layout view.
    pub(crate) fn captured(text: String) -> Self {
        Self::legacy_envelopes(text)
    }

    pub(crate) fn normalized(
        original: String,
        readable: Option<String>,
        hidden_context: usize,
        truncated: bool,
    ) -> Self {
        Self {
            original,
            readable,
            hidden_context,
            truncated,
        }
    }

    /// Presentation for one separately authorized visible agent reply. The
    /// delivered text is already the readable reply; prose wraps once in the
    /// shared reader while fenced code keeps its recorded line breaks.
    pub(crate) fn agent_reply(text: String) -> Self {
        let truncated = agent_reply_is_truncated(&text);
        Self {
            original: text.clone(),
            readable: Some(text),
            hidden_context: 0,
            truncated,
        }
    }

    pub(crate) fn original(&self) -> &str {
        &self.original
    }

    pub(crate) fn readable_text(&self) -> Option<&str> {
        self.readable.as_deref()
    }

    pub(crate) fn hidden_context(&self) -> usize {
        self.hidden_context
    }

    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    /// Generic label from the normalized readable body. No provider tag is
    /// interpreted here; an unnormalized capture returns `None`.
    pub(crate) fn title(&self) -> Option<String> {
        title_from(self.readable_text()?)
    }

    fn fingerprint(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.original.hash(&mut hasher);
        self.readable.hash(&mut hasher);
        self.hidden_context.hash(&mut hasher);
        self.truncated.hash(&mut hasher);
        hasher.finish()
    }
}

fn prompt_kind_tag(kind: PromptKind) -> u8 {
    match kind {
        PromptKind::User => 0,
        PromptKind::AgentReply => 10,
        PromptKind::Mcp => 1,
        PromptKind::Edit => 2,
        PromptKind::Command => 3,
        PromptKind::Telemetry => 4,
        PromptKind::TelemetryLog => 5,
        PromptKind::Evaluation => 6,
        PromptKind::Investigation => 7,
        PromptKind::LegacyReview => 8,
        PromptKind::LegacyFinding => 9,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct PromptLayoutKey {
    source: String,
    session: String,
    worker: Option<String>,
    turn: Option<String>,
    event_id: String,
    revision: u32,
    snapshot: Option<String>,
    history_identity: Option<String>,
    capture_enabled: bool,
    kind: u8,
    generation: u64,
    presentation: u64,
    width: usize,
    original: bool,
}

#[derive(Clone, Debug)]
struct PromptLayout {
    lines: Vec<RenderedLine>,
    max_column: usize,
}

#[derive(Clone, Default)]
struct PromptLayoutCache {
    entries: Rc<RefCell<BTreeMap<PromptLayoutKey, PromptLayout>>>,
    builds: Rc<Cell<usize>>,
}

impl PromptLayoutCache {
    fn get(&self, key: &PromptLayoutKey) -> Option<PromptLayout> {
        self.entries.borrow().get(key).cloned()
    }

    fn insert(&self, key: PromptLayoutKey, layout: PromptLayout) {
        self.builds.set(self.builds.get().saturating_add(1));
        self.entries.borrow_mut().insert(key, layout);
    }

    fn clear(&self) {
        self.entries.borrow_mut().clear();
    }
}

#[derive(Clone)]
struct PromptLayoutContext {
    cache: PromptLayoutCache,
    key: PromptLayoutKey,
}

impl PromptLayoutContext {
    fn local(presentation: &PromptPresentation, kind: PromptKind) -> Self {
        Self {
            cache: PromptLayoutCache::default(),
            key: PromptLayoutKey {
                source: String::new(),
                session: String::new(),
                worker: None,
                turn: None,
                event_id: String::new(),
                revision: 0,
                snapshot: None,
                history_identity: None,
                capture_enabled: true,
                kind: prompt_kind_tag(kind),
                generation: 0,
                presentation: presentation.fingerprint(),
                width: 0,
                original: false,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn authorized(
        scope: &PromptScope,
        request: &PromptRequest,
        generation: u64,
        presentation: &PromptPresentation,
        kind: PromptKind,
        cache: PromptLayoutCache,
    ) -> Self {
        Self {
            cache,
            key: PromptLayoutKey {
                source: scope.source.clone(),
                session: scope.session.clone(),
                worker: scope.worker.clone(),
                turn: scope.turn.clone(),
                event_id: request.event_id.clone(),
                revision: request.revision,
                snapshot: request.snapshot_id.map(|snapshot| {
                    format!(
                        "{}:{}",
                        snapshot.watermark(),
                        snapshot
                            .incarnation()
                            .map(|incarnation| incarnation.to_string())
                            .unwrap_or_default()
                    )
                }),
                history_identity: request.history_identity.clone(),
                capture_enabled: scope.capture == PromptCapture::Enabled,
                kind: prompt_kind_tag(kind),
                generation,
                presentation: presentation.fingerprint(),
                width: 0,
                original: false,
            },
        }
    }

    fn key(&self, width: usize, original: bool) -> PromptLayoutKey {
        let mut key = self.key.clone();
        key.width = width;
        key.original = original;
        key
    }
}

fn presentation_matches(presentation: &PromptPresentation, query_lower: &str) -> bool {
    presentation.original().to_lowercase().contains(query_lower)
        || presentation
            .readable_text()
            .is_some_and(|text| text.to_lowercase().contains(query_lower))
}

fn agent_reply_is_truncated(text: &str) -> bool {
    text.starts_with("[Truncated excerpt:") || text.contains("\n\n[... omission:")
}

fn title_from(text: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let first = first.trim_start_matches('#').trim_start();
    Some(if first.is_empty() {
        "Runtime context".into()
    } else {
        first.into()
    })
}

#[derive(Clone, Debug)]
struct RenderedLine {
    text: String,
    source: usize,
}

/// Owns the wrapped/raw layout, reading position and presentation of one
/// captured text. The shell can render it full-screen or inside the inspector.
pub(crate) struct PromptBody {
    presentation: PromptPresentation,
    kind: PromptKind,
    original: bool,
    readable_row: usize,
    original_row: usize,
    column: usize,
    max_row: usize,
    max_column: usize,
    page: usize,
    width: usize,
    lines: Vec<RenderedLine>,
    layout: Option<PromptLayoutContext>,
    /// Preserved reading anchor across viewport changes; cleared by a key.
    resize_anchor: Option<(usize, usize)>,
}

impl PromptBody {
    fn new(presentation: PromptPresentation, kind: PromptKind) -> Self {
        let layout = PromptLayoutContext::local(&presentation, kind);
        Self::new_with_layout(presentation, kind, Some(layout))
    }

    fn new_with_layout(
        presentation: PromptPresentation,
        kind: PromptKind,
        layout: Option<PromptLayoutContext>,
    ) -> Self {
        let original = match kind {
            PromptKind::User | PromptKind::AgentReply => presentation.readable_text().is_none(),
            _ => true,
        };
        Self {
            presentation,
            kind,
            original,
            readable_row: 0,
            original_row: 0,
            column: 0,
            max_row: 0,
            max_column: 0,
            page: 1,
            width: 0,
            lines: Vec::new(),
            layout,
            resize_anchor: None,
        }
    }

    fn row_mut(&mut self) -> &mut usize {
        if self.original {
            &mut self.original_row
        } else {
            &mut self.readable_row
        }
    }

    fn row(&self) -> usize {
        if self.original {
            self.original_row
        } else {
            self.readable_row
        }
    }

    pub(crate) fn original(&self) -> bool {
        self.original
    }

    fn set_original(&mut self, original: bool) {
        if self.kind == PromptKind::User && self.original != original {
            self.original = original;
            self.lines.clear();
            self.resize_anchor = None;
        }
    }

    fn toggle(&mut self) {
        self.set_original(!self.original);
    }

    pub(crate) fn truncated(&self) -> bool {
        self.presentation.truncated()
    }

    pub(crate) fn hidden_context(&self) -> usize {
        self.presentation.hidden_context()
    }

    /// One reader key. Request selection belongs to the navigator: these keys
    /// only move the visible text.
    pub(crate) fn key(&mut self, code: KeyCode) {
        self.resize_anchor = None;
        let max_row = self.max_row;
        let page = self.page.max(1);
        let row = self.row_mut();
        match code {
            KeyCode::Down | KeyCode::Char('j') => *row = row.saturating_add(1).min(max_row),
            KeyCode::Up | KeyCode::Char('k') => *row = row.saturating_sub(1),
            KeyCode::PageDown => *row = row.saturating_add(page).min(max_row),
            KeyCode::PageUp => *row = row.saturating_sub(page),
            KeyCode::Home => {
                *row = 0;
                if self.original {
                    self.column = 0;
                }
            }
            KeyCode::End => *row = max_row,
            KeyCode::Left if self.original => {
                self.column = self.column.saturating_sub(TAB_COLUMNS);
            }
            KeyCode::Right if self.original => {
                self.column = self.column.saturating_add(TAB_COLUMNS).min(self.max_column);
            }
            _ => {}
        }
    }

    fn display_text(&self) -> Cow<'_, str> {
        if self.original {
            return Cow::Borrowed(self.presentation.original());
        }
        match self.presentation.readable_text() {
            Some("") if self.presentation.hidden_context() != 0 => Cow::Borrowed(
                "This request contains runtime context only. Press z for the captured text.",
            ),
            Some(text) => Cow::Borrowed(text),
            None => Cow::Borrowed("Readable form unavailable.\nPress z for the captured text."),
        }
    }

    fn build(&self, width: usize) -> Vec<RenderedLine> {
        if width == 0 {
            return Vec::new();
        }
        let text = self.display_text();
        if self.original {
            text.split('\n')
                .enumerate()
                .map(|(source, line)| RenderedLine {
                    text: display_line(line),
                    source,
                })
                .collect()
        } else {
            let mut rows = Vec::new();
            let mut fence: Option<(char, usize)> = None;
            for (source, line) in text.split('\n').enumerate() {
                let marker = code_fence_marker(line);
                let rendered = display_line(line);
                let preserve_code = fence.is_some() || marker.is_some();
                if let Some((character, length)) = marker {
                    match fence {
                        None => fence = Some((character, length)),
                        Some((open, minimum)) if open == character && length >= minimum => {
                            fence = None;
                        }
                        Some(_) => {}
                    }
                }
                if preserve_code {
                    // Code blocks keep their own line breaks and indentation.
                    // Long code lines remain available through original layout
                    // with horizontal panning instead of being reflowed.
                    rows.push(RenderedLine {
                        text: rendered,
                        source,
                    });
                } else {
                    for wrapped in wrap_line(&rendered, width) {
                        rows.push(RenderedLine {
                            text: wrapped,
                            source,
                        });
                    }
                }
            }
            rows
        }
    }

    fn anchor(&self) -> Option<(usize, usize)> {
        let row = self.row().min(self.lines.len().checked_sub(1)?);
        let source = self.lines.get(row)?.source;
        let start = self.lines.iter().position(|line| line.source == source)?;
        Some((source, row - start))
    }

    fn restore_anchor(&mut self, source: usize, within: usize) {
        let row = self
            .lines
            .iter()
            .position(|line| line.source == source)
            .or_else(|| {
                self.lines
                    .iter()
                    .position(|line| line.source > source)
                    .or_else(|| self.lines.len().checked_sub(1))
            })
            .unwrap_or_default();
        let count = self
            .lines
            .iter()
            .filter(|line| line.source == self.lines[row].source)
            .count();
        let row = row.saturating_add(within.min(count.saturating_sub(1)));
        *self.row_mut() = row;
    }

    /// Rebuilds the layout for the new viewport. A width change keeps the first
    /// visible source line (and the offset within it), so resizing does not jump
    /// to unrelated text when wrapping changes.
    fn viewport(&mut self, width: usize, height: usize) {
        let width = width.max(1);
        let height = height.max(1);
        let resized = width != self.width || height != self.page;
        let anchor = if resized && !self.lines.is_empty() {
            self.resize_anchor.or_else(|| self.anchor())
        } else {
            None
        };
        if self.width != width || self.lines.is_empty() {
            let key = self
                .layout
                .as_ref()
                .map(|context| context.key(width, self.original));
            let cached = key.as_ref().and_then(|key| {
                self.layout
                    .as_ref()
                    .and_then(|context| context.cache.get(key))
            });
            if let Some(layout) = cached {
                self.width = width;
                self.lines = layout.lines;
                self.max_column = layout.max_column;
            } else {
                self.width = width;
                self.lines = self.build(width);
                self.max_column = self
                    .lines
                    .iter()
                    .map(|line| usize::from(line.text.as_str().cell_width()))
                    .max()
                    .unwrap_or_default()
                    .saturating_sub(width);
                if let (Some(key), Some(context)) = (key, self.layout.as_ref()) {
                    context.cache.insert(
                        key,
                        PromptLayout {
                            lines: self.lines.clone(),
                            max_column: self.max_column,
                        },
                    );
                }
            }
        }
        self.page = height;
        self.max_row = self.lines.len().saturating_sub(self.page);
        if let Some((source, within)) = anchor {
            self.restore_anchor(source, within);
            self.resize_anchor = Some((source, within));
        }
        let max_row = self.max_row;
        let row = self.row_mut();
        *row = (*row).min(max_row);
        self.column = self.column.min(self.max_column);
    }

    pub(crate) fn first_visible_line(&self) -> Option<&str> {
        self.lines.get(self.row()).map(|line| line.text.as_str())
    }
}

/// Terminal presentation of locally captured content.
pub(crate) struct PromptScreen {
    body: PromptBody,
    pub(crate) acknowledge: Option<mpsc::Sender<()>>,
    pub(crate) active: Arc<Mutex<bool>>,
    guarded_active: Arc<AtomicBool>,
    expires: Option<Instant>,
}

impl PromptScreen {
    pub(crate) fn new(text: String, receiver: PromptReceiver, now: Instant) -> Self {
        let presentation = if receiver.kind == PromptKind::AgentReply {
            PromptPresentation::agent_reply(text)
        } else {
            PromptPresentation::legacy_envelopes(text)
        };
        Self::new_with_presentation(presentation, receiver, now)
    }

    pub(crate) fn new_with_presentation(
        presentation: PromptPresentation,
        receiver: PromptReceiver,
        now: Instant,
    ) -> Self {
        Self::new_inner(presentation, receiver, now, None)
    }

    /// Reader for one separately authorized visible agent reply. The reply is
    /// readable text; it stays open until the caller closes it, while the
    /// existing protected guard still controls disclosure.
    pub(crate) fn new_agent_reply(text: String, receiver: PromptReceiver, now: Instant) -> Self {
        Self::new_inner(PromptPresentation::agent_reply(text), receiver, now, None)
    }

    fn new_with_layout(
        presentation: PromptPresentation,
        receiver: PromptReceiver,
        now: Instant,
        layout: PromptLayoutContext,
    ) -> Self {
        Self::new_inner(presentation, receiver, now, Some(layout))
    }

    fn new_inner(
        presentation: PromptPresentation,
        receiver: PromptReceiver,
        now: Instant,
        layout: Option<PromptLayoutContext>,
    ) -> Self {
        let PromptReceiver {
            acknowledgement,
            active,
            guarded_active,
            kind,
            ..
        } = receiver;
        let protected = kind != PromptKind::User;
        let layout = layout.or_else(|| Some(PromptLayoutContext::local(&presentation, kind)));
        let expires = match kind {
            PromptKind::AgentReply => None,
            _ => protected.then_some(now + DISPLAY_LIFETIME),
        };
        Self {
            body: PromptBody::new_with_layout(presentation, kind, layout),
            acknowledge: protected.then_some(acknowledgement),
            active,
            guarded_active,
            expires,
        }
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        if self.body.kind == PromptKind::AgentReply {
            return !self.guarded_active.load(Ordering::Acquire);
        }
        self.expires
            .is_some_and(|expires| now >= expires || !self.guarded_active.load(Ordering::Acquire))
    }

    pub(crate) fn expires_at(&self) -> Option<Instant> {
        self.expires
    }

    pub(crate) fn original(&self) -> bool {
        self.body.original()
    }

    pub(crate) fn set_original(&mut self, original: bool) {
        self.body.set_original(original);
    }

    pub(crate) fn truncated(&self) -> bool {
        self.body.truncated()
    }

    pub(crate) fn hidden_context(&self) -> usize {
        self.body.hidden_context()
    }

    pub(crate) fn title(&self) -> Option<String> {
        self.body.presentation.title()
    }

    pub(crate) fn first_visible_line(&self) -> Option<&str> {
        self.body.first_visible_line()
    }

    pub(crate) fn key(&mut self, code: KeyCode) {
        if code == KeyCode::Char('z') && self.body.kind == PromptKind::User {
            self.body.toggle();
            return;
        }
        self.body.key(code);
    }

    /// Draws the private screen over the whole terminal.
    pub(crate) fn draw(&mut self, frame: &mut Frame) {
        let footer_lines = if matches!(self.body.kind, PromptKind::User | PromptKind::AgentReply) {
            2
        } else {
            1
        };
        let [main, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(footer_lines)])
            .areas(frame.area());
        let title = match (self.body.kind, self.body.original) {
            (PromptKind::User, true) if main.width >= 51 => {
                "User prompt · captured text · original layout".to_owned()
            }
            (PromptKind::User, true) => "User prompt · original layout".to_owned(),
            (PromptKind::User, false) => "User prompt · readable".to_owned(),
            (PromptKind::AgentReply, _) if main.width >= 51 => "Agent reply · readable".to_owned(),
            (PromptKind::AgentReply, _) => "Agent reply".to_owned(),
            (kind, _) => kind.title().to_owned(),
        };
        self.draw_region(frame, main, title);

        let keys = match (self.body.kind, self.body.original) {
            (PromptKind::User, true) => "z Readable · ←→ pan · ↑↓/PgUp/PgDn scroll · Esc close",
            (PromptKind::User, false) => "z Original layout · ↑↓/PgUp/PgDn scroll · Esc close",
            (PromptKind::AgentReply, _) => "↑↓/PgUp/PgDn scroll · Esc Back",
            _ => "↑↓/PgUp/PgDn scroll · Esc close · closes after 25s",
        };
        let status = if self.body.kind == PromptKind::User && self.body.original {
            format!("Column {} · local source", self.body.column + 1)
        } else if self.body.truncated() {
            if self.body.kind == PromptKind::AgentReply {
                "Truncated excerpt · reader limit · open Activity for the full record".into()
            } else {
                "Reader limit: text clipped · open Activity for the captured record".into()
            }
        } else if self.body.hidden_context() == 1 {
            "1 runtime context block hidden".into()
        } else if self.body.hidden_context() > 1 {
            format!(
                "{} runtime context blocks hidden",
                self.body.hidden_context()
            )
        } else if matches!(self.body.kind, PromptKind::User | PromptKind::AgentReply) {
            "Read from this local source".into()
        } else {
            "Closes after 25s".into()
        };
        frame.render_widget(
            Paragraph::new(
                if matches!(self.body.kind, PromptKind::User | PromptKind::AgentReply) {
                    vec![Line::from(keys), Line::from(status)]
                } else {
                    vec![Line::from(keys)]
                },
            ),
            foot,
        );
    }

    /// Draws the same body inside a caller-provided region.
    pub(crate) fn draw_region(&mut self, frame: &mut Frame, area: Rect, title: String) {
        let block = panel(title);
        let interior = block.inner(area);
        let width = usize::from(interior.width);
        let height = usize::from(interior.height);
        if width == 0 || height == 0 {
            frame.render_widget(block, area);
            return;
        }
        self.body.viewport(width, height);
        let row = self.body.row();
        let column = if self.body.original {
            self.body.column
        } else {
            0
        };
        let visible = self.body.lines.iter().skip(row).take(height).map(|line| {
            Line::from(if self.body.original {
                slice_line(&line.text, column, width)
            } else {
                line.text.clone()
            })
        });
        frame.render_widget(
            Paragraph::new(visible.collect::<Vec<_>>()).block(block),
            area,
        );
    }
}

/// Exact captured request metadata kept by the navigation model.
#[derive(Clone, Debug)]
pub(crate) struct PromptRequest {
    pub(crate) anchor: WorkAnchor,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) observed_at_unix_ns: u64,
    pub(crate) snapshot_id: Option<ReadSnapshot>,
    pub(crate) history_identity: Option<String>,
    /// Adapter-normalized label. When absent, the list shows a generic prompt
    /// label rather than exposing internal turn identifiers.
    pub(crate) title: Option<String>,
}

impl From<&PromptEntry> for PromptRequest {
    fn from(entry: &PromptEntry) -> Self {
        Self {
            anchor: entry.anchor.clone(),
            event_id: entry.event_id.clone(),
            revision: entry.revision,
            observed_at_unix_ns: entry.timestamp,
            snapshot_id: entry.snapshot_id,
            history_identity: entry.history_identity.clone(),
            title: None,
        }
    }
}

impl PromptRequest {
    pub(crate) fn key(&self) -> (String, u32) {
        (self.event_id.clone(), self.revision)
    }

    fn entry(&self) -> PromptEntry {
        PromptEntry {
            anchor: self.anchor.clone(),
            event_id: self.event_id.clone(),
            revision: self.revision,
            timestamp: self.observed_at_unix_ns,
            snapshot_id: self.snapshot_id,
            history_identity: self.history_identity.clone(),
        }
    }

    fn label(&self) -> String {
        self.title
            .as_deref()
            .map(visible_text)
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| crate::time_format::timestamp(self.observed_at_unix_ns))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptCapture {
    /// Availability has not established the source's capture policy.
    Unknown,
    Enabled,
    Disabled,
    MetadataOnly,
}

/// The exact scope every list and read is checked against.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptScope {
    pub(crate) source: String,
    pub(crate) session: String,
    pub(crate) worker: Option<String>,
    pub(crate) turn: Option<String>,
    pub(crate) capture: PromptCapture,
    /// Only navigated to when the caller verified it belongs to this session.
    pub(crate) main_session: Option<WorkAnchor>,
}

impl PromptScope {
    pub(crate) fn session(anchor: &WorkAnchor, capture: PromptCapture) -> Self {
        Self {
            source: anchor.source.clone(),
            session: anchor.session.clone(),
            worker: anchor.worker.clone(),
            turn: anchor.turn.clone(),
            capture,
            main_session: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptFocus {
    Navigator,
    Chooser,
    Reader,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptStatus {
    Loading {
        older: bool,
    },
    Loaded {
        retained_cap: Option<usize>,
        earlier_available: bool,
        limited: bool,
    },
    EmptyScope,
    CaptureDisabled,
    MissingIdentity,
    Denied(String),
    MissingCapture,
    OutOfScope(String),
    Stale(String),
    Error(String),
    Unavailable(String),
}

impl PromptStatus {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::Loading { .. } => String::new(),
            Self::Loaded {
                retained_cap,
                earlier_available,
                limited,
            } => {
                if *limited && !*earlier_available
                    && let Some(cap) = retained_cap
                {
                    return format!("Retained window cap {cap} · older history in Activity");
                }
                String::new()
            }
            Self::EmptyScope => "No user prompts were captured for this session.".into(),
            Self::CaptureDisabled => "Content capture is disabled for this source.".into(),
            Self::MissingIdentity => "Prompt history needs a session or agent ID.".into(),
            Self::Denied(reason) => format!("Could not read prompt source · {reason}"),
            Self::MissingCapture => {
                "The selected request is no longer in the captured source · older history is in Activity."
                    .into()
            }
            Self::OutOfScope(reason) => format!("That read is outside the selected request · {reason}"),
            Self::Stale(reason) => format!("The captured source changed · {reason}"),
            Self::Error(reason) => format!("Could not load prompts · {reason}"),
            Self::Unavailable(reason) => format!("Prompt history is unavailable · {reason}"),
        }
    }
}

/// Retained window facts supplied with a page. The navigator never claims a
/// complete transcript: `limited` says the adapter's cap was reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub(crate) struct PromptPageMeta {
    pub(crate) retained_cap: Option<usize>,
    pub(crate) earlier_available: bool,
    pub(crate) limited: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PromptAccepted {
    Accepted,
    Late(PromptLate),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptLate {
    /// The reader was closed or the section navigated away before delivery.
    Superseded,
    /// The delivery does not match the selected request or exact scope.
    OutOfScope,
}

/// What the shell must do next. The navigator never performs a read itself.
#[derive(Debug)]
pub(crate) enum PromptInput {
    Ignored,
    Handled,
    Read {
        entry: PromptEntry,
        original: bool,
        /// Echo this epoch when the delivery arrives.
        epoch: u64,
    },
    /// Return one layer: reader -> navigator/chooser was already handled; this
    /// one leaves the Prompts section for the inspector tabs.
    Back,
    ReaderClosed,
    MainSession(WorkAnchor),
    LoadEarlier,
    Retry,
    NoRequests,
}

#[derive(Clone, Debug, Default)]
struct PromptChooser {
    open: bool,
    highlighted: usize,
}

/// Temporary body retained only for an exact loaded identity. `generation`
/// fences cached content across a revocation, source change or capture-policy
/// change; the request identity adds revision, scope, snapshot and history.
#[derive(Clone, Debug)]
struct CachedBody {
    snapshot_id: Option<ReadSnapshot>,
    history_identity: Option<String>,
    capture: PromptCapture,
    generation: u64,
    presentation: PromptPresentation,
}

#[derive(Clone, Debug, Default)]
struct PromptSearch {
    active: bool,
    editing: bool,
    query: String,
    /// Matching request keys, newest first.
    matches: Vec<(String, u32)>,
    current: usize,
    previous_selection: Option<usize>,
    previous_key: Option<(String, u32)>,
    previous_focus: Option<PromptFocus>,
    previous_reader: bool,
}

pub(crate) struct PromptNavigator {
    scope: PromptScope,
    owner_label: Option<String>,
    requests: Vec<PromptRequest>,
    selected: usize,
    focus: PromptFocus,
    chooser: PromptChooser,
    reader: Option<PromptScreen>,
    reader_key: Option<(String, u32)>,
    bodies: BTreeMap<(String, u32), CachedBody>,
    layouts: PromptLayoutCache,
    preview_generation: u64,
    search: PromptSearch,
    reading: bool,
    read_error: Option<String>,
    direct: bool,
    original: BTreeSet<(String, u32)>,
    status: PromptStatus,
    notice: Option<String>,
    retained_cap: Option<usize>,
    earlier_available: bool,
    limited: bool,
    load_generation: u64,
    loading_older: bool,
    reader_epoch: u64,
    index_offset: usize,
    wide: bool,
    page_size: usize,
    pointer_rows: Vec<(Rect, usize)>,
    pointer_reader: Rect,
    pointer_chooser: Rect,
}

impl PromptNavigator {
    pub(crate) fn new(scope: PromptScope) -> Self {
        let focus = PromptFocus::Navigator;
        let status = if scope.capture == PromptCapture::Disabled {
            PromptStatus::CaptureDisabled
        } else {
            PromptStatus::Loading { older: false }
        };
        Self {
            scope,
            owner_label: None,
            requests: Vec::new(),
            selected: 0,
            focus,
            chooser: PromptChooser::default(),
            reader: None,
            reader_key: None,
            bodies: BTreeMap::new(),
            layouts: PromptLayoutCache::default(),
            preview_generation: 0,
            search: PromptSearch::default(),
            reading: false,
            read_error: None,
            direct: false,
            original: BTreeSet::new(),
            status,
            notice: None,
            retained_cap: None,
            earlier_available: false,
            limited: false,
            load_generation: 0,
            loading_older: false,
            reader_epoch: 0,
            index_offset: 0,
            wide: true,
            page_size: 0,
            pointer_rows: Vec::new(),
            pointer_reader: Rect::ZERO,
            pointer_chooser: Rect::ZERO,
        }
    }

    pub(crate) fn scope(&self) -> &PromptScope {
        &self.scope
    }

    pub(crate) fn set_capture(&mut self, capture: PromptCapture) {
        if self.scope.capture != capture {
            self.scope.capture = capture;
        }
        if capture != PromptCapture::Enabled {
            self.invalidate_previews();
        }
    }

    /// Drops every temporary body and bumps the preview generation so a late
    /// delivery from an earlier authorization cannot paint old content.
    pub(crate) fn revoke_previews(&mut self) {
        self.invalidate_previews();
    }

    fn invalidate_previews(&mut self) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.bodies.clear();
        self.layouts.clear();
        self.search = PromptSearch::default();
        self.reading = false;
        self.take_reader();
    }

    fn layout_context(
        &self,
        request: &PromptRequest,
        presentation: &PromptPresentation,
    ) -> PromptLayoutContext {
        PromptLayoutContext::authorized(
            &self.scope,
            request,
            self.preview_generation,
            presentation,
            PromptKind::User,
            self.layouts.clone(),
        )
    }

    fn clear_search(&mut self) {
        self.search = PromptSearch::default();
    }

    fn prune_bodies(&mut self) {
        let requests = &self.requests;
        let capture = self.scope.capture;
        let generation = self.preview_generation;
        self.bodies.retain(|key, body| {
            capture == PromptCapture::Enabled
                && body.capture == PromptCapture::Enabled
                && body.generation == generation
                && requests.iter().any(|request| {
                    request.key() == *key
                        && request.snapshot_id == body.snapshot_id
                        && request.history_identity == body.history_identity
                })
        });
        if !self.bodies.is_empty() && self.search.active {
            self.recompute_matches();
        }
    }

    pub(crate) fn focus(&self) -> PromptFocus {
        self.focus
    }

    pub(crate) fn status(&self) -> &PromptStatus {
        &self.status
    }

    pub(crate) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub(crate) fn requests(&self) -> &[PromptRequest] {
        &self.requests
    }

    pub(crate) fn selected_index(&self) -> Option<usize> {
        (!self.requests.is_empty()).then_some(self.selected)
    }

    pub(crate) fn selected_request(&self) -> Option<&PromptRequest> {
        self.requests.get(self.selected)
    }

    pub(crate) fn selected_ordinal(&self) -> Option<usize> {
        self.selected_request().map(|_| self.selected + 1)
    }

    pub(crate) fn set_page_size(&mut self, page: usize) {
        self.page_size = page.max(1);
    }

    pub(crate) fn page_size(&self) -> usize {
        self.page_size
    }

    pub(crate) fn open_direct(&mut self) {
        self.direct = true;
        self.focus = PromptFocus::Reader;
    }

    pub(crate) fn begin_load(&mut self) -> u64 {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.loading_older = false;
        self.status = PromptStatus::Loading { older: false };
        self.load_generation
    }

    /// True only while the first prompt page has not arrived yet, so callers
    /// can avoid painting a full-screen placeholder frame for fast loads.
    pub(crate) fn loading_initial_page(&self) -> bool {
        self.load_generation != 0
            && self.requests.is_empty()
            && matches!(self.status, PromptStatus::Loading { older: false })
    }

    /// Loads older retained references. Returns `None` when there is nothing to
    /// ask for; the shell must not invent a page request.
    pub(crate) fn begin_older(&mut self) -> Option<u64> {
        if !self.earlier_available
            || self.loading_older
            || matches!(self.status, PromptStatus::Loading { .. })
        {
            return None;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        self.loading_older = true;
        self.status = PromptStatus::Loading { older: true };
        Some(self.load_generation)
    }

    pub(crate) fn begin_retry(&mut self) -> u64 {
        self.begin_load()
    }

    pub(crate) fn retry_available(&self) -> bool {
        self.read_error.is_some()
            || matches!(
                self.status,
                PromptStatus::Denied(_)
                    | PromptStatus::Unavailable(_)
                    | PromptStatus::Error(_)
                    | PromptStatus::MissingIdentity
            )
    }

    fn in_scope(&self, request: &PromptRequest) -> bool {
        request.anchor.source == self.scope.source
            && request.anchor.session == self.scope.session
            && request.anchor.worker == self.scope.worker
            && self
                .scope
                .turn
                .as_ref()
                .is_none_or(|turn| request.anchor.turn.as_ref() == Some(turn))
    }

    fn merge(&mut self, mut incoming: Vec<PromptRequest>, older: bool) {
        if !older {
            self.requests.clear();
        }
        self.requests.append(&mut incoming);
        self.requests.sort_by(|left, right| {
            left.observed_at_unix_ns
                .cmp(&right.observed_at_unix_ns)
                .then_with(|| left.event_id.cmp(&right.event_id))
                .then_with(|| left.revision.cmp(&right.revision))
        });
        self.requests
            .dedup_by(|left, right| left.key() == right.key());
    }

    /// Accepts one bounded page. `token` is the value returned by
    /// [`Self::begin_load`]/[`Self::begin_older`]; a superseded token is
    /// discarded with a visible reason.
    pub(crate) fn accept_page(
        &mut self,
        token: u64,
        requests: Vec<PromptRequest>,
        meta: PromptPageMeta,
    ) -> bool {
        if token != self.load_generation {
            self.notice = Some("Discarded a late prompt response for a superseded view.".into());
            return false;
        }
        let older = self.loading_older;
        let selected_key = self.selected_request().map(PromptRequest::key);
        let previous = self.selected;
        let (requests, outside): (Vec<_>, Vec<_>) = requests
            .into_iter()
            .partition(|request| self.in_scope(request));
        if !outside.is_empty() {
            self.notice = Some(format!(
                "Ignored {} request(s) outside the selected source, session or worker scope.",
                outside.len()
            ));
        }
        self.merge(requests, older);
        self.prune_bodies();
        if self.requests.is_empty() {
            self.selected = 0;
            self.status = PromptStatus::EmptyScope;
            self.earlier_available = false;
            self.invalidate_previews();
            return true;
        }
        self.selected = match selected_key.as_ref() {
            Some(key) => self
                .requests
                .iter()
                .position(|row| row.key() == *key)
                .unwrap_or_else(|| {
                    self.notice = Some(
                        "The selected request is no longer recorded · kept the nearest request."
                            .into(),
                    );
                    previous.min(self.requests.len() - 1)
                }),
            // No prior selection: newest first, as Python opens Prompts.
            None => self.requests.len() - 1,
        };
        // A reader requests another page by stepping back at the oldest
        // loaded prompt. PageUp in the index instead keeps its selection.
        if older && self.focus == PromptFocus::Reader && previous == 0 && self.selected > 0 {
            self.selected -= 1;
            self.take_reader();
        }
        self.retained_cap = meta.retained_cap;
        self.earlier_available = meta.earlier_available;
        self.limited = meta.limited;
        self.loading_older = false;
        self.status = PromptStatus::Loaded {
            retained_cap: self.retained_cap,
            earlier_available: self.earlier_available,
            limited: self.limited,
        };
        true
    }

    pub(crate) fn deny(&mut self, reason: impl Into<String>) {
        self.loading_older = false;
        self.invalidate_previews();
        self.status =
            PromptStatus::Denied(public_diagnostic(reason.into(), "Prompt access was denied"));
    }

    pub(crate) fn unavailable(&mut self, reason: impl Into<String>) {
        self.loading_older = false;
        self.invalidate_previews();
        self.status = PromptStatus::Unavailable(public_diagnostic(
            reason.into(),
            "The prompt source is unavailable",
        ));
    }

    pub(crate) fn capture_disabled(&mut self) {
        self.invalidate_previews();
        self.status = PromptStatus::CaptureDisabled;
    }

    pub(crate) fn missing_identity(&mut self) {
        self.invalidate_previews();
        self.status = PromptStatus::MissingIdentity;
    }

    pub(crate) fn missing_capture(&mut self) {
        self.invalidate_previews();
        self.status = PromptStatus::MissingCapture;
    }

    pub(crate) fn out_of_scope(&mut self, reason: impl Into<String>) {
        self.invalidate_previews();
        self.status = PromptStatus::OutOfScope(public_diagnostic(
            reason.into(),
            "The request scope did not match",
        ));
    }

    pub(crate) fn stale(&mut self, reason: impl Into<String>) {
        self.loading_older = false;
        self.invalidate_previews();
        self.status = PromptStatus::Stale(public_diagnostic(
            reason.into(),
            "Reopen Prompts to refresh the source",
        ));
    }

    pub(crate) fn fail(&mut self, reason: impl Into<String>) {
        self.invalidate_previews();
        self.status = PromptStatus::Error(public_diagnostic(
            reason.into(),
            "The reader could not load this page",
        ));
    }

    pub(super) fn set_owner_label(&mut self, label: String) {
        self.owner_label = Some(label);
    }

    /// Disclosure shown next to the navigator, separate from the loaded status.
    pub(crate) fn disclosure(&self) -> Option<String> {
        if self.scope.capture == PromptCapture::Disabled {
            return Some("Content capture is disabled for this source.".into());
        }
        if self.scope.capture == PromptCapture::MetadataOnly {
            return Some("Metadata only · captured text is unavailable for this source.".into());
        }
        self.scope.worker.as_ref().map(|_| {
            let mut disclosure = String::from("Worker-scoped · ");
            if let Some(label) = &self.owner_label {
                disclosure.push_str(&visible_text(label));
                disclosure.push_str(" · ");
            }
            disclosure.push_str("main-session requests are not included.");
            if self.scope.main_session.is_some() {
                disclosure.push_str(" m Main session");
            }
            disclosure
        })
    }

    pub(crate) fn set_layout(&mut self, width: u16) {
        let wide = width >= WIDE_PROMPTS_COLUMNS;
        if wide == self.wide {
            return;
        }
        self.wide = wide;
        if self.reader.is_some() {
            // A focused reader stays a reader across the breakpoint.
            return;
        }
        match (self.focus, wide) {
            (PromptFocus::Navigator, false) => self.focus = PromptFocus::Chooser,
            (PromptFocus::Chooser, true) => {
                self.chooser.open = false;
                self.focus = PromptFocus::Navigator;
            }
            _ => {}
        }
    }

    pub(crate) fn is_wide(&self) -> bool {
        self.wide
    }

    fn default_focus(&self) -> PromptFocus {
        if self.wide {
            PromptFocus::Navigator
        } else {
            PromptFocus::Chooser
        }
    }

    fn preferred_original(&self, key: &(String, u32)) -> bool {
        self.original.contains(key)
    }

    fn current_key(&self) -> Option<(String, u32)> {
        self.selected_request().map(PromptRequest::key)
    }

    fn read(&mut self, original: bool) -> PromptInput {
        if self.scope.capture == PromptCapture::Disabled
            || self.scope.capture == PromptCapture::MetadataOnly
        {
            return PromptInput::NoRequests;
        }
        let Some(request) = self.selected_request() else {
            return PromptInput::NoRequests;
        };
        let entry = request.entry();
        self.clear_search();
        // A new request must not keep the previous body (or its identity).
        self.take_reader();
        self.read_error = None;
        self.reading = true;
        self.focus = PromptFocus::Reader;
        PromptInput::Read {
            entry,
            original,
            epoch: self.reader_epoch,
        }
    }

    /// Opens the selected request only when the caller explicitly entered the
    /// reader (P opens directly, or Enter/Right selected a prompt). Browsing a
    /// prompt page never issues an implicit read.
    pub(crate) fn open_selected_if_needed(&mut self) -> Option<(PromptEntry, u64)> {
        if self.focus != PromptFocus::Reader {
            return None;
        }
        let key = self.current_key()?;
        if self.reading || self.reader_key.as_ref() == Some(&key) {
            return None;
        }
        match self.reopen() {
            PromptInput::Read { entry, epoch, .. } => Some((entry, epoch)),
            _ => None,
        }
    }

    fn select(&mut self, index: usize) {
        if self.requests.is_empty() {
            self.selected = 0;
        } else {
            self.selected = index.min(self.requests.len() - 1);
        }
    }

    fn step(&mut self, older: bool) -> bool {
        if self.requests.is_empty() {
            return false;
        }
        if older {
            if self.selected == 0 {
                return false;
            }
            self.selected -= 1;
        } else {
            if self.selected + 1 >= self.requests.len() {
                return false;
            }
            self.selected += 1;
        }
        true
    }

    fn select_edge(&mut self, older: bool) {
        if self.requests.is_empty() {
            return;
        }
        self.selected = if older { 0 } else { self.requests.len() - 1 };
    }

    fn drop_stale_reader(&mut self) {
        if self.reader_key != self.current_key() {
            self.take_reader();
        }
    }

    fn toggle_original(&mut self) {
        let Some(key) = self.current_key() else {
            return;
        };
        if self.original.contains(&key) {
            self.original.remove(&key);
        } else {
            self.original.insert(key.clone());
        }
        let original = self.original.contains(&key);
        if self.reader_key.as_ref() == Some(&key)
            && let Some(reader) = &mut self.reader
        {
            reader.set_original(original);
        }
    }

    fn reopen(&mut self) -> PromptInput {
        let original = self
            .current_key()
            .is_some_and(|key| self.preferred_original(&key));
        self.read(original)
    }

    fn cached_body(&self, request: &PromptRequest) -> Option<&CachedBody> {
        let body = self.bodies.get(&request.key())?;
        (self.scope.capture == PromptCapture::Enabled
            && body.capture == PromptCapture::Enabled
            && body.generation == self.preview_generation
            && body.snapshot_id == request.snapshot_id
            && body.history_identity == request.history_identity
            && self.in_scope(request))
        .then_some(body)
    }

    fn recompute_matches(&mut self) {
        let query = self.search.query.trim().to_lowercase();
        let mut matches = Vec::new();
        if !query.is_empty() {
            for request in self.requests.iter().rev() {
                if let Some(body) = self.cached_body(request)
                    && presentation_matches(&body.presentation, &query)
                {
                    matches.push(request.key());
                }
            }
        }
        self.search.matches = matches;
        if self.search.current >= self.search.matches.len() {
            self.search.current = 0;
        }
    }

    fn start_search(&mut self) {
        if self.search.active {
            self.search.editing = true;
            return;
        }
        self.search = PromptSearch {
            active: true,
            editing: true,
            query: String::new(),
            matches: Vec::new(),
            current: 0,
            previous_selection: self.selected_index(),
            previous_key: self.current_key(),
            previous_focus: Some(self.focus),
            previous_reader: self.reader_key.is_some() && self.reader_key == self.current_key(),
        };
    }

    fn open_cached(&mut self, request: &PromptRequest) -> bool {
        let Some(body) = self.cached_body(request).cloned() else {
            return false;
        };
        let layout = self.layout_context(request, &body.presentation);
        let (delivery, receiver) = crate::workbench::prompt_channel(PromptKind::User);
        drop(delivery);
        let mut reader =
            PromptScreen::new_with_layout(body.presentation, receiver, Instant::now(), layout);
        if self.preferred_original(&request.key()) {
            reader.set_original(true);
        }
        self.take_reader();
        self.reader = Some(reader);
        self.reader_key = Some(request.key());
        self.reading = false;
        self.read_error = None;
        self.focus = PromptFocus::Reader;
        true
    }

    fn focus_match(&mut self, index: usize) -> PromptInput {
        let Some(key) = self.search.matches.get(index).cloned() else {
            return PromptInput::Handled;
        };
        let Some(position) = self
            .requests
            .iter()
            .position(|request| request.key() == key)
        else {
            self.recompute_matches();
            return PromptInput::Handled;
        };
        self.selected = position;
        self.search.current = index;
        let request = self.requests[position].clone();
        if self.open_cached(&request) {
            // A loaded body is already authorized for this exact identity.
        } else {
            self.notice = Some("That loaded prompt is no longer available.".into());
        }
        PromptInput::Handled
    }

    fn exit_search_restore(&mut self) -> PromptInput {
        let previous_key = self.search.previous_key.clone();
        let previous_selection = self.search.previous_selection;
        let previous_focus = self.search.previous_focus;
        let previous_reader = self.search.previous_reader;
        self.search = PromptSearch::default();
        if let Some(key) = previous_key {
            if let Some(index) = self
                .requests
                .iter()
                .position(|request| request.key() == key)
            {
                self.selected = index;
            } else if let Some(index) = previous_selection {
                self.selected = index.min(self.requests.len().saturating_sub(1));
            }
        }
        self.focus = previous_focus.unwrap_or_else(|| self.default_focus());
        if previous_reader {
            if let Some(request) = self.selected_request().cloned() {
                if self.open_cached(&request) {
                    self.focus = PromptFocus::Reader;
                } else if self.reader_key != self.current_key() {
                    self.take_reader();
                }
            }
        } else if self.reader_key != self.current_key() {
            self.take_reader();
        }
        PromptInput::Handled
    }

    fn search_key(&mut self, code: KeyCode) -> Option<PromptInput> {
        if !self.search.active {
            return None;
        }
        if self.search.editing {
            match code {
                KeyCode::Esc => return Some(self.exit_search_restore()),
                KeyCode::Enter => {
                    self.recompute_matches();
                    self.search.editing = false;
                    if self.search.matches.is_empty() {
                        self.notice = Some(
                            "No loaded prompt matches this search · search only covers prompts already read in this scope."
                                .into(),
                        );
                        return Some(PromptInput::Handled);
                    }
                    self.notice = None;
                    self.search.current = 0;
                    return Some(self.focus_match(0));
                }
                KeyCode::Backspace => {
                    self.search.query.pop();
                    self.recompute_matches();
                    self.search.current = 0;
                    return Some(PromptInput::Handled);
                }
                KeyCode::Char(character) if !character.is_control() => {
                    self.search.query.push(character);
                    self.recompute_matches();
                    self.search.current = 0;
                    return Some(PromptInput::Handled);
                }
                _ => return Some(PromptInput::Handled),
            }
        }
        match code {
            KeyCode::Esc => Some(self.exit_search_restore()),
            KeyCode::Enter | KeyCode::Char('n') => {
                if self.search.matches.is_empty() {
                    self.recompute_matches();
                }
                if self.search.matches.is_empty() {
                    return Some(PromptInput::Handled);
                }
                let next = (self.search.current + 1) % self.search.matches.len();
                Some(self.focus_match(next))
            }
            KeyCode::Char('N') => {
                if self.search.matches.is_empty() {
                    return Some(PromptInput::Handled);
                }
                let previous = if self.search.current == 0 {
                    self.search.matches.len() - 1
                } else {
                    self.search.current - 1
                };
                Some(self.focus_match(previous))
            }
            KeyCode::Char('/') => {
                self.search.editing = true;
                Some(PromptInput::Handled)
            }
            _ => {
                // Leaving search by another action clears the transient query
                // while keeping the current selection.
                self.clear_search();
                None
            }
        }
    }

    pub(crate) fn search_editing(&self) -> bool {
        self.search.active && self.search.editing
    }

    pub(crate) fn search_active(&self) -> bool {
        self.search.active
    }

    pub(crate) fn search_scope_label(&self) -> String {
        match (&self.scope.worker, &self.scope.turn) {
            (Some(_), Some(_)) => "worker turn scope".into(),
            (Some(_), None) => "worker scope".into(),
            (None, Some(_)) => "selected turn".into(),
            (None, None) => "this session".into(),
        }
    }

    pub(crate) fn search_status_line(&self) -> Option<String> {
        if !self.search.active {
            return None;
        }
        let scope = self.search_scope_label();
        if self.search.editing {
            return Some(format!(
                "Search loaded prompts · {scope} · /{}_ · Enter search · Esc cancel",
                self.search.query
            ));
        }
        let count = self.search.matches.len();
        if count == 0 {
            return Some(format!("No loaded prompt matches · {scope} · Esc clear"));
        }
        Some(format!(
            "Search loaded prompts · {scope} · /{} · {}/{} · n/N next/previous · Esc clear",
            self.search.query,
            self.search.current.min(count - 1) + 1,
            count
        ))
    }

    /// Routes one key while the prompt navigator, chooser or reader owns focus.
    /// The shell must not send this key to the history-page actions.
    pub(crate) fn key(&mut self, code: KeyCode) -> PromptInput {
        if self.search.editing {
            return self.search_key(code).unwrap_or(PromptInput::Handled);
        }
        if self.search.active
            && let Some(input) = self.search_key(code)
        {
            return input;
        }
        if code == KeyCode::Char('/')
            && !self.chooser.open
            && matches!(
                self.focus,
                PromptFocus::Navigator | PromptFocus::Reader | PromptFocus::Chooser
            )
        {
            self.start_search();
            return PromptInput::Handled;
        }
        if code == KeyCode::Char('[')
            && self.selected == 0
            && self.earlier_available
            && !self.chooser.open
        {
            return PromptInput::LoadEarlier;
        }
        if self.focus != PromptFocus::Reader && !self.chooser.open {
            match code {
                KeyCode::PageUp if self.earlier_available => return PromptInput::LoadEarlier,
                KeyCode::Char('R') if self.retry_available() => return PromptInput::Retry,
                _ => {}
            }
        }
        if code == KeyCode::Char('m')
            && self.scope.worker.is_some()
            && let Some(main) = &self.scope.main_session
        {
            return PromptInput::MainSession(main.clone());
        }
        match self.focus {
            PromptFocus::Reader => match code {
                KeyCode::Enter | KeyCode::Right if !self.reading && !self.reader_open() => {
                    self.reopen()
                }
                KeyCode::Left
                    if self
                        .reader
                        .as_ref()
                        .is_some_and(|reader| reader.body.original && reader.body.column > 0) =>
                {
                    if let Some(reader) = &mut self.reader {
                        reader.key(code);
                    }
                    PromptInput::Handled
                }
                KeyCode::Esc if self.direct => self.back(),
                KeyCode::Left if self.direct && self.requests.is_empty() => self.back(),
                KeyCode::Left | KeyCode::Esc => {
                    self.close_reader();
                    PromptInput::ReaderClosed
                }
                KeyCode::Char('R') if self.read_error.is_some() => self.reopen(),
                KeyCode::Char('R') if self.retry_available() => PromptInput::Retry,
                KeyCode::Char('z') => {
                    self.toggle_original();
                    PromptInput::Handled
                }
                KeyCode::Char('[') if self.step(true) => self.reopen(),
                KeyCode::Char(']') if self.step(false) => self.reopen(),
                KeyCode::Char('l') => {
                    let previous = self.selected;
                    self.select_edge(false);
                    if self.selected != previous {
                        self.reopen()
                    } else {
                        PromptInput::Handled
                    }
                }
                _ => {
                    if let Some(reader) = &mut self.reader {
                        reader.key(code);
                        PromptInput::Handled
                    } else {
                        PromptInput::Ignored
                    }
                }
            },
            PromptFocus::Chooser => self.chooser_key(code),
            PromptFocus::Navigator => match code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.step(true);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.step(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Home => {
                    self.select_edge(true);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::End => {
                    self.select_edge(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Enter | KeyCode::Right => self.read(
                    self.current_key()
                        .is_some_and(|key| self.preferred_original(&key)),
                ),
                KeyCode::Char('[') => {
                    self.step(true);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char(']') => {
                    self.step(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char('l') => {
                    self.select_edge(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char('z') => {
                    self.toggle_original();
                    PromptInput::Handled
                }
                KeyCode::Left | KeyCode::Esc => PromptInput::Back,
                _ => PromptInput::Ignored,
            },
        }
    }

    fn chooser_key(&mut self, code: KeyCode) -> PromptInput {
        if self.chooser.open {
            match code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.chooser.highlighted = self.chooser.highlighted.saturating_sub(1);
                    PromptInput::Handled
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.chooser.highlighted = self
                        .chooser
                        .highlighted
                        .saturating_add(1)
                        .min(self.requests.len().saturating_sub(1));
                    PromptInput::Handled
                }
                KeyCode::Home => {
                    self.chooser.highlighted = 0;
                    PromptInput::Handled
                }
                KeyCode::End => {
                    self.chooser.highlighted = self.requests.len().saturating_sub(1);
                    PromptInput::Handled
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if self.requests.is_empty() {
                        self.chooser.open = false;
                        return PromptInput::NoRequests;
                    }
                    self.selected = self.chooser.highlighted;
                    self.chooser.open = false;
                    // Confirming the current value reads too.
                    self.reopen()
                }
                KeyCode::Esc => {
                    self.chooser.open = false;
                    PromptInput::Handled
                }
                _ => PromptInput::Handled,
            }
        } else {
            match code {
                KeyCode::Up | KeyCode::Down | KeyCode::Char(' ') => {
                    if self.requests.is_empty() {
                        return PromptInput::NoRequests;
                    }
                    self.chooser.open = true;
                    self.chooser.highlighted = self.selected;
                    PromptInput::Handled
                }
                KeyCode::Home => {
                    self.select_edge(true);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::End => {
                    self.select_edge(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Enter | KeyCode::Right => self.read(
                    self.current_key()
                        .is_some_and(|key| self.preferred_original(&key)),
                ),
                KeyCode::Char('[') => {
                    self.step(true);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char(']') => {
                    self.step(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char('l') => {
                    self.select_edge(false);
                    self.drop_stale_reader();
                    PromptInput::Handled
                }
                KeyCode::Char('z') => {
                    self.toggle_original();
                    PromptInput::Handled
                }
                KeyCode::Left | KeyCode::Esc => PromptInput::Back,
                _ => PromptInput::Ignored,
            }
        }
    }

    pub(super) fn section_navigation_available(&self) -> bool {
        !self.chooser.open
    }

    pub(crate) fn chooser_open(&self) -> bool {
        self.chooser.open
    }

    pub(crate) fn highlighted(&self) -> usize {
        self.chooser.highlighted
    }

    pub(crate) fn reader_open(&self) -> bool {
        self.reader.is_some()
    }

    pub(crate) fn read_pending(&self) -> bool {
        self.reading
    }

    pub(crate) fn pending_entry(&self, epoch: u64, entry: &PromptEntry) -> bool {
        self.reading
            && self.reader_epoch == epoch
            && self
                .selected_request()
                .is_some_and(|selected| selected.entry() == *entry)
    }

    pub(crate) fn fail_read(&mut self, reason: String) {
        self.invalidate_previews();
        self.reading = false;
        self.read_error = Some(public_diagnostic(
            reason,
            "The reader could not open this prompt",
        ));
    }

    pub(crate) fn reader(&mut self) -> Option<&mut PromptScreen> {
        self.reader.as_mut()
    }

    pub(crate) fn reader_ref(&self) -> Option<&PromptScreen> {
        self.reader.as_ref()
    }

    /// Removes the currently displayed body.
    pub(crate) fn take_reader(&mut self) -> Option<PromptScreen> {
        self.reader_epoch = self.reader_epoch.wrapping_add(1);
        self.reader_key = None;
        self.reading = false;
        self.reader.take()
    }

    pub(crate) fn close_reader(&mut self) -> Option<PromptScreen> {
        self.clear_search();
        let reader = self.take_reader();
        self.focus = self.default_focus();
        reader
    }

    /// Delivery of a source-verified body. Rejects a superseded epoch or an
    /// identity that is not the exact selected request.
    pub(crate) fn accept_reader(
        &mut self,
        epoch: u64,
        key: (String, u32),
        text: String,
        receiver: PromptReceiver,
        now: Instant,
    ) -> PromptAccepted {
        self.accept_reader_presentation(
            epoch,
            key,
            PromptPresentation::captured(text),
            receiver,
            now,
        )
    }

    pub(crate) fn accept_reader_presentation(
        &mut self,
        epoch: u64,
        key: (String, u32),
        presentation: PromptPresentation,
        receiver: PromptReceiver,
        now: Instant,
    ) -> PromptAccepted {
        if epoch != self.reader_epoch {
            self.notice = Some("Discarded a late prompt delivery for a closed reader.".into());
            return PromptAccepted::Late(PromptLate::Superseded);
        }
        if self.scope.capture != PromptCapture::Enabled {
            self.notice =
                Some("Discarded a prompt delivery without enabled content capture.".into());
            return PromptAccepted::Late(PromptLate::OutOfScope);
        }
        let Some(request) = self
            .requests
            .iter()
            .find(|request| request.key() == key)
            .cloned()
        else {
            self.notice =
                Some("Discarded a prompt delivery that is outside the selected request.".into());
            return PromptAccepted::Late(PromptLate::OutOfScope);
        };
        if self.current_key().as_ref() != Some(&key) || !self.in_scope(&request) {
            self.notice =
                Some("Discarded a prompt delivery that is outside the selected request.".into());
            return PromptAccepted::Late(PromptLate::OutOfScope);
        }
        let layout = self.layout_context(&request, &presentation);
        self.bodies.insert(
            key.clone(),
            CachedBody {
                snapshot_id: request.snapshot_id,
                history_identity: request.history_identity.clone(),
                capture: self.scope.capture,
                generation: self.preview_generation,
                presentation: presentation.clone(),
            },
        );
        let original = self.preferred_original(&key) || presentation.readable_text().is_none();
        if original {
            self.original.insert(key.clone());
        }
        let mut reader = PromptScreen::new_with_layout(presentation, receiver, now, layout);
        reader.set_original(original);
        self.reader = Some(reader);
        self.reader_key = Some(key);
        self.reading = false;
        self.focus = PromptFocus::Reader;
        PromptAccepted::Accepted
    }

    /// Leaves the Prompts section. A late delivery after this call is discarded.
    pub(crate) fn back(&mut self) -> PromptInput {
        self.invalidate_previews();
        self.chooser.open = false;
        self.focus = self.default_focus();
        PromptInput::Back
    }

    pub(crate) fn status_line(&self) -> String {
        let mut line = self.status.message();
        if let Some(notice) = &self.notice {
            line.push_str(" · ");
            line.push_str(notice);
        }
        line
    }

    pub(crate) fn hints(&self) -> String {
        let mut hints = match self.focus {
            PromptFocus::Reader
                if self
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.body.original && reader.body.max_column > 0) =>
            {
                "←→ Pan · ↑↓ Scroll · [ ] Previous/next · / Search · z Readable · Esc Back"
            }
            PromptFocus::Reader
                if self
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.body.original) =>
            {
                "↑↓ / PgUp/PgDn Scroll · [ ] Previous/next · z Readable · / Search · Esc Back"
            }
            PromptFocus::Reader => {
                "↑↓ / PgUp/PgDn Scroll · [ ] Previous/next · z Original layout · / Search · Esc Back"
            }
            PromptFocus::Chooser if self.chooser.open => {
                "↑↓ Choose · Home/End · Enter/Space Confirm · Esc Cancel"
            }
            PromptFocus::Chooser => "↑↓ Choose · Enter Read · / Search · Esc Back",
            PromptFocus::Navigator => {
                "↑↓ Choose · Enter/→ Read · Home/End · [ ] Previous/next · l Latest · / Search · Esc Back"
            }
        }
        .to_owned();
        self.append_retry_hint(&mut hints);
        hints
    }

    pub(crate) fn hints_for(&self, width: u16) -> String {
        if width >= 70 {
            return self.hints();
        }
        let mut hints = match self.focus {
            PromptFocus::Reader
                if self
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.body.original && reader.body.max_column > 0) =>
            {
                "←→ Pan · ↑↓ Scroll · [ ] Prompts · Esc Back"
            }
            PromptFocus::Reader
                if self
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.body.original) =>
            {
                "↑↓ Scroll · [ ] Prev/next · z Readable · / Search · Esc Back"
            }
            PromptFocus::Reader => "↑↓ Scroll · [ ] Prev/next · z Original · / Search · Esc Back",
            PromptFocus::Chooser if self.chooser.open => "↑↓ · Enter Read · Esc Cancel",
            PromptFocus::Chooser => "↑↓ Choose · Enter Read · Esc Back",
            PromptFocus::Navigator => "↑↓ Choose · Enter Read · Esc Back",
        }
        .to_owned();
        self.append_retry_hint(&mut hints);
        hints
    }

    fn append_retry_hint(&self, hints: &mut String) {
        if self.retry_available() && !self.chooser.open {
            hints.push_str(" · R Retry");
        }
    }

    /// Pointer regions are recorded by the renderer, never inferred from text.
    pub(super) fn mouse(&mut self, event: crossterm::event::MouseEvent) -> Option<KeyCode> {
        use crossterm::event::{MouseButton, MouseEventKind};
        let position = (event.column, event.row).into();
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, index)) = self
                    .pointer_rows
                    .iter()
                    .find(|(area, _)| area.contains(position))
                {
                    self.selected = *index;
                    self.chooser.open = false;
                    // Read this exact row; compact chooser focus would treat
                    // Enter as opening the menu again rather than reading it.
                    self.focus = PromptFocus::Navigator;
                    return Some(KeyCode::Enter);
                }
                if self.pointer_chooser.contains(position) {
                    self.focus = PromptFocus::Chooser;
                    return Some(KeyCode::Char(' '));
                }
                None
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if !self.chooser.open && self.pointer_reader.contains(position) =>
            {
                self.focus = PromptFocus::Reader;
                Some(if event.kind == MouseEventKind::ScrollDown {
                    KeyCode::Down
                } else {
                    KeyCode::Up
                })
            }
            _ => None,
        }
    }

    pub(super) fn clear_pointer(&mut self) {
        self.pointer_rows.clear();
        self.pointer_reader = Rect::ZERO;
        self.pointer_chooser = Rect::ZERO;
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame, area: Rect) {
        self.clear_pointer();
        if area.width < crate::MIN_WIDTH || area.height < crate::MIN_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small · resize · Esc back").centered(),
                area,
            );
            return;
        }
        self.set_layout(area.width);
        let [body, status] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
        if self.requests.is_empty() {
            self.draw_empty(frame, body);
        } else if self.wide {
            self.draw_wide(frame, body);
        } else {
            self.draw_compact(frame, body);
        }
        let status_text = self
            .search_status_line()
            .unwrap_or_else(|| self.status_line());
        frame.render_widget(
            Paragraph::new(roster_cell(&status_text, status.width)).style(theme::muted()),
            status,
        );
        if !self.wide && self.chooser.open {
            self.draw_chooser(frame, body);
        }
    }

    fn draw_wide(&mut self, frame: &mut Frame, area: Rect) {
        let index_width = 34.min(area.width.saturating_sub(12)).max(10);
        let [index, reader] =
            crate::components::columns(frame, area, Constraint::Length(index_width));
        self.draw_index(frame, index);
        self.draw_reader(frame, reader);
    }

    fn draw_empty(&self, frame: &mut Frame, area: Rect) {
        let mut lines = vec![Line::styled(self.empty_label(), heading_style())];
        match &self.status {
            PromptStatus::Loading { .. } => {}
            PromptStatus::CaptureDisabled => {
                lines.push(Line::from("Content capture is disabled for this source."));
                lines.push(Line::styled(
                    "Recorded metadata remains in Activity.",
                    theme::muted(),
                ));
            }
            PromptStatus::EmptyScope => {
                lines.push(Line::from(
                    "No user prompts were captured for this session.",
                ));
                lines.push(Line::styled(
                    "Recorded events remain available in Activity.",
                    theme::muted(),
                ));
            }
            PromptStatus::MissingIdentity => {
                lines.push(Line::from(
                    "Return to the session list and select a recorded session.",
                ));
            }
            PromptStatus::Denied(reason)
            | PromptStatus::Unavailable(reason)
            | PromptStatus::Error(reason)
            | PromptStatus::Stale(reason)
            | PromptStatus::OutOfScope(reason) => {
                lines.push(Line::from(visible_text(reason)));
                lines.push(Line::styled("R Retry · Esc Back", theme::muted()));
            }
            _ => {
                lines.push(Line::from("Prompt text is unavailable for this session."));
                lines.push(Line::styled(
                    "Check the status below or return to Activity.",
                    theme::muted(),
                ));
            }
        }
        if self.scope.capture != PromptCapture::Disabled
            && let Some(disclosure) = self.disclosure()
        {
            lines.push(Line::styled(disclosure, theme::muted()));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .centered()
                .wrap(Wrap { trim: false })
                .block(panel("Prompt history")),
            area,
        );
    }

    fn draw_index(&mut self, frame: &mut Frame, area: Rect) {
        let title = "Requests".to_owned();
        let block = panel(title);
        let inner = block.inner(area);
        let height = usize::from(inner.height);
        let width = usize::from(inner.width.saturating_sub(1));
        if height == 0 || width == 0 {
            frame.render_widget(block, area);
            return;
        }
        if self.selected < self.index_offset {
            self.index_offset = self.selected;
        } else if self.selected >= self.index_offset + height {
            self.index_offset = self.selected + 1 - height;
        }
        let last = (self.index_offset + height).min(self.requests.len());
        let mut lines = Vec::new();
        if self.requests.is_empty() {
            lines.push(Line::from(self.empty_label()));
        }
        for index in self.index_offset..last {
            self.pointer_rows.push((
                Rect::new(
                    inner.x,
                    inner.y + (index - self.index_offset) as u16,
                    inner.width,
                    1,
                ),
                index,
            ));
            let request = &self.requests[index];
            let focused = self.focus == PromptFocus::Navigator;
            let marker = if index != self.selected {
                " "
            } else if focused {
                "›"
            } else {
                "·"
            };
            let text = roster_cell(
                &format!("{marker} {}", request.label()),
                u16::try_from(width).unwrap_or(u16::MAX),
            );
            let line = Line::from(text);
            lines.push(if index == self.selected && focused {
                line.style(selection_style())
            } else if index == self.selected {
                line.style(heading_style())
            } else {
                line
            });
        }
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn empty_label(&self) -> String {
        match &self.status {
            PromptStatus::CaptureDisabled => "Capture disabled".into(),
            PromptStatus::MissingIdentity => "Needs a session or agent ID".into(),
            PromptStatus::EmptyScope => "No captured requests".into(),
            PromptStatus::Denied(_) => "Could not read source".into(),
            PromptStatus::Loading { .. } => "Loading…".into(),
            PromptStatus::Unavailable(_) => "Prompt history unavailable".into(),
            PromptStatus::Error(_) => "Could not load prompts".into(),
            PromptStatus::Stale(_) => "Prompt history changed".into(),
            _ => "No requests".into(),
        }
    }

    fn draw_reader(&mut self, frame: &mut Frame, area: Rect) {
        self.pointer_reader = area;
        if self.reader.is_some()
            && self.reader_key == self.current_key()
            && let Some(reader) = &mut self.reader
        {
            let title = if reader.body.kind == PromptKind::User && reader.body.original {
                "Prompt · captured text · original layout"
            } else if reader.body.kind == PromptKind::User {
                "Prompt · readable"
            } else {
                "Prompt"
            }
            .to_owned();
            reader.draw_region(frame, area, title);
            return;
        }
        let title = "Prompt".to_owned();
        let lines = self.reader_placeholder_lines();
        frame.render_widget(
            Paragraph::new(lines)
                .block(panel(title))
                .wrap(Wrap { trim: false }),
            area,
        );
    }

    fn reader_placeholder_lines(&self) -> Vec<Line<'static>> {
        if self.reading {
            return vec![Line::from("Loading prompt…")];
        }
        if let Some(reason) = &self.read_error {
            return vec![
                Line::from(visible_text(reason)),
                Line::styled("[ ] Previous/next · R Retry · Esc Back", theme::muted()),
            ];
        }
        if self.scope.capture == PromptCapture::Disabled {
            return vec![Line::from("Content capture is disabled for this source.")];
        }
        if self.scope.capture == PromptCapture::MetadataOnly {
            return vec![Line::from(
                "Prompt text is unavailable for metadata-only capture.",
            )];
        }
        match &self.status {
            PromptStatus::Denied(reason)
            | PromptStatus::Unavailable(reason)
            | PromptStatus::Error(reason)
            | PromptStatus::Stale(reason)
            | PromptStatus::OutOfScope(reason) => vec![
                Line::from(visible_text(reason)),
                Line::styled("R Retry · Esc Back", theme::muted()),
            ],
            _ => vec![
                Line::from("Enter to read this prompt."),
                Line::styled("↑↓ read another request", theme::muted()),
            ],
        }
    }

    fn draw_compact(&mut self, frame: &mut Frame, area: Rect) {
        let [chooser, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
        let text = if self.requests.is_empty() {
            format!("Request · {}", self.empty_label())
        } else {
            let highlighted = if self.chooser.open {
                self.chooser.highlighted
            } else {
                self.selected
            };
            let marker = if self.chooser.open { "▴" } else { "▾" };
            format!("Request · {}  {marker}", self.requests[highlighted].label())
        };
        let mut line = Line::from(roster_cell(&text, chooser.width));
        if self.focus == PromptFocus::Chooser {
            line = line.style(selection_style());
        }
        self.pointer_chooser = chooser;
        frame.render_widget(Paragraph::new(line), chooser);
        self.draw_reader(frame, body);
    }

    fn draw_chooser(&mut self, frame: &mut Frame, area: Rect) {
        if self.requests.is_empty() || area.height < 4 {
            return;
        }
        let max_popup_height = area.height.saturating_sub(1);
        let max_rows = usize::from(max_popup_height.saturating_sub(2)).clamp(1, 10);
        let rows = self.requests.len().min(max_rows);
        let width = area.width.saturating_sub(2).clamp(20, 78);
        let height = u16::try_from(rows + 2).unwrap_or(u16::MAX);
        let popup = centered(area, width, height);
        crate::components::open_overlay(frame, area, popup);
        let items = self.requests.iter().map(|request| {
            ListItem::new(roster_cell(
                request.label().as_str(),
                width.saturating_sub(4),
            ))
        });
        let mut state = ListState::default().with_selected(Some(self.chooser.highlighted));
        // Keep the highlighted choice visible using the actual rendered row
        // count after a resize, not the unconstrained 10-row popup.
        *state.offset_mut() = self.chooser.highlighted.saturating_sub(rows - 1);
        frame.render_stateful_widget(
            List::new(items)
                .block(crate::components::dialog(" Requests ", popup.width))
                .highlight_symbol("› ")
                .highlight_style(selection_style()),
            popup,
            &mut state,
        );
        self.pointer_rows.clear();
        self.pointer_reader = Rect::ZERO;
        for row in 0..popup.height.saturating_sub(2) {
            let index = state.offset() + usize::from(row);
            if index < self.requests.len() {
                self.pointer_rows.push((
                    Rect::new(
                        popup.x + 1,
                        popup.y + 1 + row,
                        popup.width.saturating_sub(2),
                        1,
                    ),
                    index,
                ));
            }
        }
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect {
        x,
        y,
        width: width.min(area.width),
        height: height.min(area.height),
    }
}

/// Match only complete leading runtime envelopes recognized by the Python
/// reader. Any context in the middle of the user's request remains part of the
/// request. Retained as the compatibility path until adapters normalize.
fn readable_request(text: &str) -> (&str, usize) {
    let mut remaining = text.trim_start();
    let mut blocks = 0;
    while let Some(rest) = remove_context(remaining) {
        remaining = rest.trim_start();
        blocks += 1;
    }
    if blocks == 0 {
        (text, 0)
    } else {
        (remaining, blocks)
    }
}

fn remove_context(text: &str) -> Option<&str> {
    let (candidate, repository_header) =
        if let Some(header) = text.strip_prefix("# AGENTS.md instructions for ") {
            let (path, remainder) = header.split_once('\n')?;
            if path.is_empty() {
                return None;
            }
            (remainder.trim_start(), true)
        } else {
            (text, false)
        };
    let (open, content) = candidate.strip_prefix('<')?.split_once('>')?;
    let tag = open
        .split(|character: char| character.is_ascii_whitespace())
        .next()?;
    if !matches!(
        tag,
        "environment_context"
            | "environment_details"
            | "skills_instructions"
            | "user_instructions"
            | "developer_instructions"
            | "system_instructions"
            | "system-reminder"
            | "INSTRUCTIONS"
            | "skill"
            | "local-command-caveat"
            | "local-command-stdout"
            | "local-command-stderr"
    ) || open.trim_ascii_end().ends_with('/')
        || (repository_header && tag != "INSTRUCTIONS")
    {
        return None;
    }
    let closing = format!("</{tag}>");
    let (body, tail) = content.split_once(&closing)?;
    // A same-name opener makes the first close ambiguous. Preserve that text.
    let nested = format!("<{tag}");
    if body.match_indices(&nested).any(|(index, _)| {
        body[index + nested.len()..]
            .starts_with(|character: char| character == '>' || character.is_ascii_whitespace())
    }) {
        return None;
    }
    Some(tail)
}

fn code_fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let character = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = trimmed.chars().take_while(|c| *c == character).count();
    (length >= 3).then_some((character, length))
}

fn display_line(line: &str) -> String {
    let mut expanded = String::new();
    let mut column = 0;
    for (index, segment) in line.split('\t').enumerate() {
        if index != 0 {
            let spaces = TAB_COLUMNS - column % TAB_COLUMNS;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        }
        let segment = visible_text(segment);
        column += usize::from(segment.as_str().cell_width());
        expanded.push_str(&segment);
    }
    expanded
}

fn wrap_line(line: &str, width: usize) -> Vec<String> {
    let span = Span::raw(line);
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut columns = 0;
    let mut word_break = None;
    for item in span.styled_graphemes(Style::default()) {
        let cells = usize::from(item.symbol.cell_width());
        if columns + cells > width && !current.is_empty() {
            if let Some((byte, previous_columns)) = word_break.take() {
                let tail = current.split_off(byte);
                rows.push(std::mem::replace(&mut current, tail));
                columns -= previous_columns;
            }
            if columns + cells > width && !current.is_empty() {
                rows.push(std::mem::take(&mut current));
                columns = 0;
            }
        }
        current.push_str(item.symbol);
        columns += cells;
        if item.symbol.chars().all(char::is_whitespace) {
            word_break = Some((current.len(), columns));
        }
    }
    rows.push(current);
    rows
}

fn slice_line(line: &str, column: usize, width: usize) -> String {
    let span = Span::raw(line);
    let mut visible = String::new();
    let mut cursor = 0;
    let end = column + width;
    for item in span.styled_graphemes(Style::default()) {
        let next = cursor + usize::from(item.symbol.cell_width());
        if next > column && cursor < end {
            if cursor < column || next > end {
                let cells = next.min(end) - cursor.max(column);
                visible.extend(std::iter::repeat_n(' ', cells));
            } else {
                visible.push_str(item.symbol);
            }
        }
        if next >= end {
            break;
        }
        cursor = next;
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::prompt_channel;
    use ratatui::{Terminal, backend::TestBackend};

    fn scope() -> PromptScope {
        PromptScope {
            source: "harness.fixture".into(),
            session: "session-1".into(),
            worker: None,
            turn: None,
            capture: PromptCapture::Enabled,
            main_session: None,
        }
    }

    fn request(index: usize) -> PromptRequest {
        PromptRequest {
            anchor: WorkAnchor {
                source: "harness.fixture".into(),
                session: "session-1".into(),
                worker: None,
                turn: Some(format!("turn-{index}")),
            },
            event_id: format!("event-{index}"),
            revision: 0,
            observed_at_unix_ns: index as u64 * 60_000_000_000,
            snapshot_id: Some(7.into()),
            history_identity: Some("history".into()),
            title: Some(format!("Fixture request {index}")),
        }
    }

    fn loaded(entries: Vec<PromptRequest>) -> (PromptNavigator, PromptPageMeta) {
        let mut navigator = PromptNavigator::new(scope());
        let token = navigator.begin_load();
        let meta = PromptPageMeta {
            retained_cap: Some(256),
            earlier_available: false,
            limited: false,
        };
        assert!(navigator.accept_page(token, entries, meta));
        (navigator, meta)
    }

    fn draw(navigator: &mut PromptNavigator, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let buffer = terminal
            .draw(|frame| navigator.draw(frame, frame.area()))
            .unwrap()
            .buffer;
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn initial_page_loading_is_distinct_from_loaded_empty_and_missing_history() {
        let mut navigator = PromptNavigator::new(scope());
        assert!(!navigator.loading_initial_page());
        let token = navigator.begin_load();
        assert!(navigator.loading_initial_page());
        assert!(navigator.accept_page(token, Vec::new(), PromptPageMeta::default()));
        assert!(!navigator.loading_initial_page());
        navigator.begin_load();
        assert!(navigator.loading_initial_page());
        navigator.missing_identity();
        assert!(!navigator.loading_initial_page());
    }

    #[test]
    fn empty_prompt_history_uses_one_clear_panel_at_wide_and_compact_sizes() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut navigator = PromptNavigator::new(scope());
            let token = navigator.begin_load();
            assert!(navigator.accept_page(token, Vec::new(), PromptPageMeta::default()));
            let rendered = draw(&mut navigator, width, height);
            assert!(rendered.contains("Prompt history"));
            assert!(rendered.contains("No user prompts were captured for this session."));
            assert!(rendered.contains("Recorded events remain available in Activity."));
            assert!(!rendered.contains("Requests ·"));
            assert!(!rendered.contains("Prompt  "));
        }

        let mut worker_scope = scope();
        worker_scope.worker = Some("exact-worker".into());
        worker_scope.main_session = Some(WorkAnchor {
            source: worker_scope.source.clone(),
            session: worker_scope.session.clone(),
            worker: None,
            turn: None,
        });
        let mut worker = PromptNavigator::new(worker_scope);
        let token = worker.begin_load();
        assert!(worker.accept_page(token, Vec::new(), PromptPageMeta::default()));
        let rendered = draw(&mut worker, 120, 32);
        assert!(rendered.contains("Worker-scoped"));
        assert!(!rendered.contains("exact-worker"));
        assert!(rendered.contains("main-session requests are not included"));
    }

    fn delivered(navigator: &mut PromptNavigator, epoch: u64, text: String) -> PromptAccepted {
        let key = navigator.current_key().unwrap();
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        navigator.accept_reader_presentation(
            epoch,
            key,
            PromptPresentation::normalized(text.clone(), Some(text), 0, false),
            receiver,
            Instant::now(),
        )
    }

    #[test]
    fn selected_prompt_opens_directly_and_brackets_read_adjacent_requests() {
        let mut navigator = loaded((1..=5).map(request).collect()).0;
        navigator.set_layout(120);
        assert_eq!(navigator.focus(), PromptFocus::Navigator);
        assert_eq!(navigator.selected_ordinal(), Some(5));
        // Browsing the index alone never reads a body.
        assert!(navigator.open_selected_if_needed().is_none());
        // Explicit P opens the reader directly on the latest selected prompt.
        navigator.open_direct();
        let (entry, epoch) = navigator
            .open_selected_if_needed()
            .expect("P opens the newest selected prompt");
        assert_eq!(entry.event_id, "event-5");
        assert_eq!(navigator.focus(), PromptFocus::Reader);
        assert!(navigator.read_pending());

        let text = (0..80)
            .map(|index| format!("Visible line {index}\n"))
            .collect::<String>();
        assert_eq!(
            delivered(&mut navigator, epoch, text),
            PromptAccepted::Accepted
        );
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Visible line 0"));
        assert!(!framed.contains("Prompt 5 of 5"));
        assert!(!framed.contains("Source  "));
        assert!(!framed.contains("Enter or Right reads"));

        let before = navigator.selected_ordinal();
        for _ in 0..10 {
            navigator.key(KeyCode::Down);
        }
        assert!(navigator.key(KeyCode::PageDown).is_handled());
        assert_eq!(navigator.selected_ordinal(), before);
        let framed = draw(&mut navigator, 120, 32);
        assert!(navigator.reader().unwrap().first_visible_line().is_some());
        assert!(!framed.contains("Prompt 5 of 5"));

        let PromptInput::Read { entry, epoch, .. } = navigator.key(KeyCode::Char('[')) else {
            panic!("previous prompt opens directly");
        };
        assert_eq!(entry.event_id, "event-4");
        assert_eq!(navigator.selected_ordinal(), Some(4));
        assert_eq!(
            delivered(&mut navigator, epoch, "Previous prompt".into()),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("Previous prompt"));

        let PromptInput::Read { entry, .. } = navigator.key(KeyCode::Char(']')) else {
            panic!("next prompt opens directly");
        };
        assert_eq!(entry.event_id, "event-5");
    }

    #[test]
    fn choosing_a_prompt_from_the_index_reads_on_enter_without_browsing_bodies() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        assert!(navigator.open_selected_if_needed().is_none());
        let PromptInput::Read { entry, epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads the selected prompt");
        };
        assert_eq!(entry.event_id, "event-3");
        assert_eq!(
            delivered(&mut navigator, epoch, "Latest prompt".into()),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("Latest prompt"));

        assert!(matches!(
            navigator.key(KeyCode::Left),
            PromptInput::ReaderClosed
        ));
        // Arrow browsing changes selection only; it neither issues a read nor
        // paints any body text.
        assert!(matches!(navigator.key(KeyCode::Up), PromptInput::Handled));
        assert_eq!(navigator.selected_ordinal(), Some(2));
        assert!(!navigator.read_pending());
        assert!(!navigator.reader_open());
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Enter to read this prompt."));
        assert!(!framed.contains("Latest prompt"));
        let PromptInput::Read { entry, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads the newly selected prompt");
        };
        assert_eq!(entry.event_id, "event-2");
    }

    #[test]
    fn compact_chooser_confirms_unchanged_and_maps_focus_across_resize() {
        let mut navigator = loaded((1..=5).map(request).collect()).0;
        navigator.set_layout(80);
        assert_eq!(navigator.focus(), PromptFocus::Chooser);
        assert_eq!(navigator.selected_ordinal(), Some(5));
        let selected_label = navigator.requests()[4].label();
        let framed = draw(&mut navigator, 80, 24);
        assert!(framed.contains(&format!("Request · {selected_label}")));
        assert!(!framed.contains("5 of 5"));

        // Space opens the chooser, Enter confirms the unchanged value.
        assert!(matches!(
            navigator.key(KeyCode::Char(' ')),
            PromptInput::Handled
        ));
        assert!(navigator.chooser_open());
        let input = navigator.key(KeyCode::Enter);
        let PromptInput::Read { entry, epoch, .. } = input else {
            panic!("confirming the chooser must read even when unchanged");
        };
        assert_eq!(entry.event_id, "event-5");
        assert!(!navigator.chooser_open());
        assert_eq!(navigator.focus(), PromptFocus::Reader);
        assert_eq!(
            delivered(&mut navigator, epoch, "Body".into()),
            PromptAccepted::Accepted
        );
        let framed = draw(&mut navigator, 60, 18);
        assert!(framed.contains(&format!("Request · {selected_label}")));
        assert_eq!(navigator.focus(), PromptFocus::Reader);

        // A focused reader stays a reader across the breakpoint.
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.focus(), PromptFocus::Reader);
        navigator.key(KeyCode::Left);
        assert_eq!(navigator.focus(), PromptFocus::Navigator);
        draw(&mut navigator, 80, 24);
        assert_eq!(navigator.focus(), PromptFocus::Chooser);
        assert_eq!(navigator.selected_ordinal(), Some(5));

        // Space opens; each compact choice stays a single line, without
        // duplicate ordinals or loaded totals.
        navigator.key(KeyCode::Char(' '));
        assert!(navigator.chooser_open());
        let framed = draw(&mut navigator, 60, 18);
        for request in navigator.requests() {
            assert!(
                framed.contains(&request.label()),
                "compact chooser must show every visible request time"
            );
        }
        assert!(!framed.contains("Request 5 of 5"));
        assert!(!framed.contains(" 01 "));
        navigator.key(KeyCode::Up);
        assert_eq!(navigator.highlighted(), 3);
        navigator.key(KeyCode::Esc);
        assert!(!navigator.chooser_open());
        assert_eq!(navigator.selected_ordinal(), Some(5));

        // Right reads without opening the chooser.
        let input = navigator.key(KeyCode::Right);
        assert!(matches!(input, PromptInput::Read { .. }));
        assert!(!navigator.chooser_open());
    }

    #[test]
    fn reader_keeps_the_visible_source_line_when_width_changes() {
        let mut navigator = loaded(vec![request(1)]).0;
        navigator.set_layout(60);
        let input = navigator.key(KeyCode::Right);
        let PromptInput::Read { epoch, .. } = input else {
            panic!("Right reads");
        };
        let text = (0..40)
            .map(|index| {
                format!("SOURCE-LINE-{index:02} with enough words to wrap at sixty columns\n")
            })
            .collect::<String>();
        assert_eq!(
            delivered(&mut navigator, epoch, text),
            PromptAccepted::Accepted
        );
        draw(&mut navigator, 60, 18);
        for _ in 0..12 {
            navigator.key(KeyCode::Down);
        }
        draw(&mut navigator, 60, 18);
        let before = navigator
            .reader()
            .unwrap()
            .first_visible_line()
            .unwrap()
            .to_owned();
        let marker = before
            .split_whitespace()
            .find(|word| word.starts_with("SOURCE-LINE-"))
            .unwrap()
            .to_owned();
        draw(&mut navigator, 120, 32);
        let after = navigator.reader().unwrap().first_visible_line().unwrap();
        assert!(
            after.contains(&marker),
            "resize must keep the visible source line: {marker} vs {after}"
        );
    }

    #[test]
    fn panning_back_in_a_long_original_does_not_close_the_prompt() {
        let mut nav = loaded(vec![request(1)]).0;
        let PromptInput::Read { epoch, .. } = nav.key(KeyCode::Enter) else {
            panic!("Enter reads");
        };
        delivered(&mut nav, epoch, "wide text ".repeat(20));
        nav.key(KeyCode::Char('z'));
        draw(&mut nav, 60, 18);
        assert!(nav.hints_for(60).contains("Pan"));
        nav.key(KeyCode::Right);
        assert!(nav.reader_ref().unwrap().body.column > 0);
        nav.key(KeyCode::Left);
        assert_eq!(nav.reader_ref().unwrap().body.column, 0);
    }

    #[test]
    fn compact_long_history_highlights_and_reads_the_same_request() {
        let mut nav = loaded((1..=100).map(request).collect()).0;
        nav.set_layout(60);
        nav.key(KeyCode::Char(' '));
        let label = nav.requests()[99].label();
        let cells = draw(&mut nav, 60, 18);
        assert!(cells.contains(&label), "{cells}");
        assert!(!cells.contains("› 100 "), "{cells}");
        assert!(
            matches!(nav.key(KeyCode::Enter), PromptInput::Read {entry, ..} if entry.event_id == "event-100")
        );
    }

    #[test]
    fn previous_crosses_the_page_boundary_without_showing_the_old_body() {
        let mut nav = PromptNavigator::new(scope());
        nav.open_direct();
        let token = nav.begin_load();
        nav.accept_page(
            token,
            vec![request(3)],
            PromptPageMeta {
                earlier_available: true,
                ..Default::default()
            },
        );
        let (_, epoch) = nav.open_selected_if_needed().unwrap();
        delivered(&mut nav, epoch, "newer body".into());
        assert!(matches!(
            nav.key(KeyCode::Char('[')),
            PromptInput::LoadEarlier
        ));
        let token = nav.begin_older().unwrap();
        nav.accept_page(token, vec![request(1), request(2)], Default::default());
        assert!(!nav.reader_open());
        assert_eq!(nav.open_selected_if_needed().unwrap().0.event_id, "event-2");
    }

    #[test]
    fn pages_preserve_request_identity_and_disclose_loaded_and_capped_history() {
        let mut navigator = PromptNavigator::new(scope());
        let token = navigator.begin_load();
        assert!(navigator.accept_page(
            token,
            (3..=5).map(request).collect(),
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: true,
                limited: false,
            },
        ));
        assert_eq!(navigator.selected_ordinal(), Some(3));
        navigator.key(KeyCode::Up);
        assert_eq!(navigator.selected_ordinal(), Some(2));
        let token = navigator.begin_older().expect("earlier page is available");
        assert!(matches!(
            navigator.status(),
            PromptStatus::Loading { older: true }
        ));
        assert!(navigator.accept_page(
            token,
            (1..=2).map(request).collect(),
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: true,
            },
        ));
        assert_eq!(navigator.selected_ordinal(), Some(4));
        assert_eq!(navigator.requests().len(), 5);
        assert!(navigator.status_line().contains("Retained window cap 256"));
        assert!(
            navigator
                .status_line()
                .contains("older history in Activity")
        );

        // A superseded page response never replaces the current page.
        let stale = navigator.begin_load();
        let current = navigator.begin_load();
        assert!(!navigator.accept_page(stale, vec![request(9)], PromptPageMeta::default(),));
        assert!(navigator.notice().unwrap().contains("Discarded"));
        assert!(navigator.accept_page(current, vec![request(9)], PromptPageMeta::default(),));
        assert_eq!(navigator.selected_ordinal(), Some(1));

        // An exact empty scope is distinct from loading and from a cap.
        let empty = navigator.begin_load();
        assert!(navigator.accept_page(empty, Vec::new(), PromptPageMeta::default()));
        assert_eq!(navigator.status(), &PromptStatus::EmptyScope);
        assert!(draw(&mut navigator, 60, 18).contains("No user prompts were captured"));
    }

    #[test]
    fn live_arrivals_preserve_the_selected_request_until_it_disappears() {
        let mut navigator = loaded(vec![request(1), request(2)]).0;
        navigator.set_layout(120);
        assert_eq!(navigator.selected_ordinal(), Some(2));

        // A newer request arrives while the second request is selected.
        let token = navigator.begin_load();
        assert!(navigator.accept_page(
            token,
            vec![request(1), request(2), request(3)],
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        assert_eq!(navigator.selected_ordinal(), Some(2));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        assert!(navigator.notice().is_none());

        // The selected identity disappears: keep the nearest request and say so.
        let token = navigator.begin_load();
        assert!(navigator.accept_page(
            token,
            vec![request(1), request(3)],
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        assert!(navigator.notice().unwrap().contains("no longer recorded"));
        assert!(navigator.selected_ordinal().is_some());
    }

    #[test]
    fn prompt_reads_stay_open_until_closed_and_late_deliveries_are_scoped() {
        let mut navigator = loaded(vec![request(1), request(2)]).0;
        navigator.set_layout(80);
        let framed = draw(&mut navigator, 80, 24);
        assert!(framed.contains("Fixture request 2"));
        navigator.deny("the selected source could not be read");
        assert!(
            navigator
                .status_line()
                .contains("Could not read prompt source")
        );
        assert!(navigator.status_line().contains("selected source"));
        assert!(
            navigator.selected_request().is_some(),
            "the selected request remains available after a failed read"
        );

        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Right) else {
            panic!("Right reads");
        };
        navigator.close_reader();
        assert!(!navigator.reader_open());
        assert_eq!(
            delivered(&mut navigator, epoch, "late".into()),
            PromptAccepted::Late(PromptLate::Superseded)
        );

        let reload = navigator.begin_load();
        navigator.accept_page(
            reload,
            vec![request(1), request(2)],
            PromptPageMeta::default(),
        );
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Right) else {
            panic!("Right reads");
        };
        let wrong = ("other-event".into(), 0);
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            navigator.accept_reader(epoch, wrong, "outside".into(), receiver, Instant::now()),
            PromptAccepted::Late(PromptLate::OutOfScope)
        );
        assert_eq!(
            delivered(&mut navigator, epoch, "body".into()),
            PromptAccepted::Accepted
        );
        let start = Instant::now();
        assert!(
            !navigator
                .reader_ref()
                .unwrap()
                .expired(start + Duration::from_millis(24_999))
        );
        assert!(navigator.reader_open());
        assert!(
            !navigator
                .reader_ref()
                .unwrap()
                .expired(start + Duration::from_secs(25))
        );
        assert!(navigator.reader_open());
        navigator.close_reader();
        assert!(!navigator.reader_open());
    }

    #[test]
    fn worker_scope_discloses_main_session_navigation_without_broadening() {
        let main = WorkAnchor {
            source: "harness.fixture".into(),
            session: "session-1".into(),
            worker: None,
            turn: None,
        };
        let mut worker = scope();
        worker.worker = Some("worker-a".into());
        worker.main_session = Some(main.clone());
        let mut navigator = PromptNavigator::new(worker.clone());
        let token = navigator.begin_load();
        let mut entry = request(1);
        entry.anchor.worker = Some("worker-a".into());
        assert!(navigator.accept_page(
            token,
            vec![entry],
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        navigator.set_owner_label("Kiro · Release notes › Changelog".into());
        let disclosure = navigator.disclosure().unwrap();
        assert!(disclosure.contains("Worker-scoped"));
        assert!(disclosure.contains("Kiro · Release notes › Changelog"));
        assert!(!disclosure.contains("worker-a"));
        assert!(disclosure.contains("main-session requests are not included"));
        assert_eq!(
            navigator
                .selected_request()
                .unwrap()
                .anchor
                .worker
                .as_deref(),
            Some("worker-a")
        );
        assert!(matches!(
            navigator.key(KeyCode::Char('m')),
            PromptInput::MainSession(anchor) if anchor == main
        ));

        worker.main_session = None;
        let mut lone = PromptNavigator::new(worker);
        lone.set_layout(60);
        assert!(lone.disclosure().unwrap().contains("Worker-scoped"));
        assert!(matches!(lone.key(KeyCode::Char('m')), PromptInput::Ignored));
    }

    #[test]
    fn out_of_scope_pages_and_missing_capture_are_scoped_to_the_attempted_action() {
        let mut navigator = loaded(vec![request(1)]).0;
        let token = navigator.begin_load();
        let mut other_session = request(2);
        other_session.anchor.session = "other-session".into();
        let mut other_worker = request(3);
        other_worker.anchor.worker = Some("worker-x".into());
        assert!(navigator.accept_page(
            token,
            vec![other_session, other_worker],
            PromptPageMeta::default(),
        ));
        assert!(navigator.requests().is_empty());
        assert_eq!(navigator.status(), &PromptStatus::EmptyScope);
        assert!(navigator.notice().unwrap().contains("outside"));

        navigator.missing_capture();
        assert!(
            navigator
                .status_line()
                .contains("no longer in the captured source")
        );
        navigator.stale("checkpoint moved");
        assert!(navigator.status_line().contains("source changed"));
        assert!(navigator.status_line().contains("checkpoint moved"));
        navigator.out_of_scope("worker changed");
        assert!(
            navigator
                .status_line()
                .contains("outside the selected request")
        );
    }

    #[test]
    fn availability_states_render_distinctly_at_every_supported_size() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut disabled = PromptNavigator::new(PromptScope {
                capture: PromptCapture::Disabled,
                ..scope()
            });
            let framed = draw(&mut disabled, width, height);
            assert!(framed.contains("Content capture is disabled"));
            assert!(!framed.contains("Enter or Right reads"));

            let mut missing = PromptNavigator::new(scope());
            missing.missing_identity();
            assert!(
                draw(&mut missing, width, height).contains("needs a session or agent ID")
                    || draw(&mut missing, width, height).contains("session or agent ID")
            );

            let mut failed = PromptNavigator::new(scope());
            failed.fail("receiver unavailable");
            let framed = draw(&mut failed, width, height);
            assert!(framed.contains("receiver unavailable"));
            assert!(framed.contains("Retry") || framed.contains("retry"));
            assert!(failed.hints_for(width).contains("R Retry"));

            let mut metadata = PromptNavigator::new(PromptScope {
                capture: PromptCapture::MetadataOnly,
                ..scope()
            });
            metadata.set_layout(width);
            assert!(metadata.disclosure().unwrap().contains("Metadata only"));
        }
    }

    #[test]
    fn readable_omits_only_complete_leading_context_envelopes() {
        let capture = " \n<environment_context>fixture data</environment_context>\n\
            # AGENTS.md instructions for fixture/repo\n<INSTRUCTIONS>fixture rules</INSTRUCTIONS>\n\
            Write this request.\n<environment_context>literal example</environment_context>";
        let (body, hidden) = readable_request(capture);
        assert_eq!(hidden, 2);
        assert_eq!(
            body,
            "Write this request.\n<environment_context>literal example</environment_context>"
        );
        for text in [
            "<environment_context>truncated",
            "< environment_context>not a tag</environment_context>",
            "<environment_context / >self closing</environment_context>",
            "<environment_context-extra>similar tag</environment_context>",
            "<environment_context>ambiguous <environment_context>inner</environment_context>",
            "<project>arbitrary XML</project>",
            "# AGENTS.md instructions for fixture/repo\n<skill>separate tag</skill>",
            "Example:\n<system-reminder>inline</system-reminder>",
            "```xml\n<skill>in a fence</skill>\n```",
        ] {
            assert_eq!(readable_request(text), (text, 0));
        }
    }

    #[test]
    fn original_layout_preserves_tab_stops_and_clips_graphemes_at_cell_edges() {
        assert_eq!(display_line("界\tA\tB"), "界      A       B");
        assert_eq!(display_line("safe\x1b[31m"), r"safe\u{1b}[31m");
        assert_eq!(slice_line("界e\u{301}終", 1, 3), " e\u{301} ");
        assert_eq!(slice_line("界e\u{301}終", 2, 3), "e\u{301}終");
        assert_eq!(wrap_line("word another", 10), ["word ", "another"]);
    }

    #[test]
    fn reader_word_wrap_keeps_words_and_unicode_at_eighty_columns() {
        let prose = format!(
            "The refund flag stays intact across café e\u{301} 界 👩🏽‍💻 and wrapped prose {} END_MARKER",
            "segment ".repeat(20)
        );
        let wrapped = wrap_line(&prose, 80);
        assert_eq!(
            wrapped.concat(),
            prose,
            "reader wrap never drops characters"
        );
        assert!(
            wrapped.iter().any(|row| row.contains("flag")),
            "{wrapped:?}"
        );
        assert!(
            !wrapped
                .iter()
                .any(|row| row.trim_end().ends_with("fl") || row.trim_start().starts_with("ag")),
            "{wrapped:?}"
        );
        assert!(!wrapped.concat().contains('\u{FFFD}'));
        assert!(wrapped.concat().contains('界'));
        assert!(wrapped.concat().contains('🚀') || wrapped.concat().contains('👩'));

        let (_delivery, receiver) = prompt_channel(PromptKind::AgentReply);
        let text = format!(
            "{prose}\n\n```rust\n    let refund_flag = \"café 界\";\n    let long = \"{}\";\n```\n\nFinal paragraph stays separate.",
            "y".repeat(120)
        );
        let screen = PromptScreen::new_agent_reply(text, receiver, Instant::now());
        let body = screen.body;
        let lines = body
            .build(80)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>();
        assert!(
            lines.iter().any(|line| line.trim().is_empty()),
            "blank paragraph row preserved: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("let refund_flag = \"café 界\";")),
            "fenced code keeps its line: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Final paragraph stays separate."))
        );
        assert!(!lines.iter().any(|line| line.contains('\u{FFFD}')));
    }

    fn draw_prompt(terminal: &mut Terminal<TestBackend>, prompt: &mut PromptScreen) -> String {
        let buffer = terminal.draw(|frame| prompt.draw(frame)).unwrap().buffer;
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn prompt_modes_render_and_scroll_at_wide_and_compact_sizes() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let (_delivery, receiver) = prompt_channel(PromptKind::User);
            let start = Instant::now();
            let text = format!(
                "<environment_context>FIXTURE CONTEXT</environment_context>\n\
                 Request\t{}TAIL_MARKER\n\n{}\nLAST_APPROVED_LINE",
                "界".repeat(70),
                (0..38)
                    .map(|i| format!("List item {i}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            let mut prompt = PromptScreen::new(text, receiver, start);
            let readable = draw_prompt(&mut terminal, &mut prompt);
            assert!(readable.contains("User prompt · readable"));
            assert!(readable.contains("1 runtime context block hidden"));
            assert!(readable.contains("TAIL_MARKER"));
            assert!(!readable.contains("FIXTURE CONTEXT"));

            prompt.key(KeyCode::Down);
            let moved_readable = draw_prompt(&mut terminal, &mut prompt);
            prompt.key(KeyCode::Char('z'));
            let original = draw_prompt(&mut terminal, &mut prompt);
            assert!(original.contains("captured text · original layout"));
            assert!(original.contains("FIXTURE CONTEXT"));
            assert!(!original.contains("TAIL_MARKER"));
            assert!(original.contains("Column 1"));
            for _ in 0..32 {
                prompt.key(KeyCode::Right);
            }
            assert!(draw_prompt(&mut terminal, &mut prompt).contains("TAIL_MARKER"));

            // The next layout clamps the existing horizontal position.
            terminal.backend_mut().resize(200, height);
            assert!(draw_prompt(&mut terminal, &mut prompt).contains("Column 1"));
            terminal.backend_mut().resize(width, height);
            assert!(draw_prompt(&mut terminal, &mut prompt).contains("FIXTURE CONTEXT"));
            for _ in 0..48 {
                prompt.key(KeyCode::Down);
            }
            assert!(draw_prompt(&mut terminal, &mut prompt).contains("LAST_APPROVED_LINE"));
            prompt.key(KeyCode::Home);
            assert_eq!(draw_prompt(&mut terminal, &mut prompt), original);
            prompt.key(KeyCode::Char('z'));
            assert_eq!(draw_prompt(&mut terminal, &mut prompt), moved_readable);
            assert!(!prompt.expired(start + Duration::from_millis(24_999)));
            assert!(!prompt.expired(start + Duration::from_secs(25)));
            assert!(prompt.acknowledge.is_none());
        }
    }

    #[test]
    fn reader_page_and_end_keys_move_without_changing_the_request() {
        let mut navigator = loaded(vec![request(1)]).0;
        navigator.set_layout(120);
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads");
        };
        let text = (0..100)
            .map(|index| format!("Line {index}\n"))
            .collect::<String>();
        assert_eq!(
            delivered(&mut navigator, epoch, text),
            PromptAccepted::Accepted
        );
        draw(&mut navigator, 120, 20);
        let reader = navigator.reader().unwrap();
        assert!(reader.first_visible_line().unwrap().contains("Line 0"));
        reader.key(KeyCode::PageDown);
        assert!(!reader.first_visible_line().unwrap().contains("Line 0"));
        reader.key(KeyCode::End);
        let end = reader.first_visible_line().unwrap().to_owned();
        assert!(end.starts_with("Line 8"), "{end}");
        reader.key(KeyCode::Home);
        assert!(reader.first_visible_line().unwrap().contains("Line 0"));
        assert_eq!(navigator.selected_ordinal(), Some(1));
    }

    #[test]
    fn inline_original_fallback_keeps_the_mode_toggle_in_sync() {
        let (mut navigator, _) = loaded(vec![request(1)]);
        let PromptInput::Read { epoch, entry, .. } = navigator.key(KeyCode::Right) else {
            panic!("read request");
        };
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            navigator.accept_reader_presentation(
                epoch,
                (entry.event_id, entry.revision),
                PromptPresentation::normalized("Captured request".into(), None, 0, false),
                receiver,
                Instant::now(),
            ),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 80, 24).contains("Captured request"));
        navigator.key(KeyCode::Char('z'));
        let rendered = draw(&mut navigator, 80, 24);
        assert!(rendered.contains("Readable form unavailable"));
        assert!(!rendered.contains("Captured request"));
        navigator.key(KeyCode::Char('z'));
        assert!(draw(&mut navigator, 80, 24).contains("Captured request"));
    }

    #[test]
    fn unnormalized_capture_opens_the_available_original_text() {
        let presentation = PromptPresentation::normalized(
            "<environment_context>raw</environment_context>\nRequest".into(),
            None,
            1,
            true,
        );
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        let mut prompt =
            PromptScreen::new_with_presentation(presentation, receiver, Instant::now());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let framed = draw_prompt(&mut terminal, &mut prompt);
        assert!(framed.contains("raw"));
        assert!(framed.contains("Reader limit") || prompt.truncated());
        prompt.key(KeyCode::Char('z'));
        let framed = draw_prompt(&mut terminal, &mut prompt);
        assert!(framed.contains("Readable form unavailable"));
        assert!(!framed.contains("raw"));
    }

    #[test]
    fn other_private_text_keeps_its_single_presentation() {
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        let (_delivery, receiver) = prompt_channel(PromptKind::Mcp);
        let mut prompt = PromptScreen::new(
            "<environment_context>shown literally</environment_context>".into(),
            receiver,
            Instant::now(),
        );
        let before = draw_prompt(&mut terminal, &mut prompt);
        assert!(before.contains("Granted MCP payload"));
        assert!(before.contains("shown literally"));
        assert!(!before.contains("Original layout"));
        prompt.key(KeyCode::Char('z'));
        assert_eq!(draw_prompt(&mut terminal, &mut prompt), before);
    }

    #[test]
    fn index_rows_show_one_time_or_preview_and_no_ordinals_loaded_counts_or_implicit_reads() {
        let entries = (1..=12)
            .map(|index| {
                let mut entry = request(index);
                entry.title = None;
                entry
            })
            .collect::<Vec<_>>();
        let labels = entries.iter().map(PromptRequest::label).collect::<Vec<_>>();
        let mut navigator = loaded(entries).0;
        navigator.set_layout(120);
        assert_eq!(navigator.selected_ordinal(), Some(12));
        assert_eq!(navigator.status_line(), "");
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Requests"));
        assert!(!framed.contains("oldest first"));
        assert!(!framed.contains("loaded ·"));
        assert!(!framed.contains(" 01 "));
        assert!(!framed.contains("Prompt 12"));
        assert!(framed.contains(&labels[11]));
        assert!(framed.contains("Enter to read this prompt."));
        assert!(navigator.open_selected_if_needed().is_none());

        for code in [
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Char('['),
            KeyCode::Char(']'),
            KeyCode::Char('l'),
        ] {
            assert!(matches!(navigator.key(code), PromptInput::Handled));
            assert!(!navigator.reader_open());
            assert!(!navigator.read_pending());
        }
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Enter to read this prompt."));
        assert!(!framed.contains("Prompt 12"));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-12");
    }

    #[test]
    fn row_11_and_last_row_stay_visible_in_the_index_and_chooser_after_resize() {
        let entries = (1..=20)
            .map(|index| {
                let mut entry = request(index);
                entry.title = None;
                entry
            })
            .collect::<Vec<_>>();
        let labels = entries.iter().map(PromptRequest::label).collect::<Vec<_>>();
        let mut navigator = loaded(entries.clone()).0;
        navigator.set_layout(120);
        navigator.key(KeyCode::Home);
        for _ in 0..10 {
            navigator.key(KeyCode::Down);
        }
        assert_eq!(navigator.selected_ordinal(), Some(11));
        for (width, height) in [(120, 32), (120, 12), (120, 20), (80, 24)] {
            let framed = draw(&mut navigator, width, height);
            if width >= WIDE_PROMPTS_COLUMNS {
                assert!(
                    framed.contains(&labels[10]),
                    "row 11 must remain visible at {width}x{height}\n{framed}"
                );
            }
        }
        navigator.set_layout(120);
        navigator.key(KeyCode::End);
        assert_eq!(navigator.selected_ordinal(), Some(20));
        for (width, height) in [(120, 32), (120, 12), (80, 24)] {
            let framed = draw(&mut navigator, width, height);
            if width >= WIDE_PROMPTS_COLUMNS {
                assert!(
                    framed.contains(&labels[19]),
                    "last row must remain visible at {width}x{height}\n{framed}"
                );
            }
        }

        let mut compact = loaded(entries).0;
        compact.set_layout(60);
        compact.key(KeyCode::Char(' '));
        assert!(compact.chooser_open());
        compact.key(KeyCode::Home);
        for _ in 0..10 {
            compact.key(KeyCode::Down);
        }
        assert_eq!(compact.highlighted(), 10);
        for (width, height) in [(60, 24), (60, 18), (60, 12)] {
            let framed = draw(&mut compact, width, height);
            assert!(
                framed.contains(&labels[10]),
                "row 11 must remain visible in the chooser at {width}x{height}\n{framed}"
            );
        }
        compact.key(KeyCode::End);
        assert_eq!(compact.highlighted(), 19);
        for (width, height) in [(60, 12), (60, 18), (60, 24)] {
            let framed = draw(&mut compact, width, height);
            assert!(
                framed.contains(&labels[19]),
                "last row must remain visible in the chooser at {width}x{height}\n{framed}"
            );
        }
    }

    #[test]
    fn captured_reader_wraps_prose_preserves_code_and_round_trips_original() {
        let raw = concat!(
            "<environment_context>SYNTHETIC_CONTEXT_BLOCK</environment_context>\n",
            "Build a careful response with enough words that it wraps across the narrow reading column without touching the fenced code below.\n",
            "```rust\n",
            "    let literal = \"<environment_context>literal wrapper-like prose</environment_context>\";\n",
            "    let unicode = \"界 e\u{301} café 🚀\";\n",
            "```\n",
            "Literal mid-prose <system-reminder>stays visible</system-reminder>  \n",
            "Trailing\tindentation\tkept.",
        )
        .to_owned();
        let presentation = PromptPresentation::captured(raw.clone());
        assert_eq!(presentation.original(), raw);
        assert_eq!(presentation.hidden_context(), 1);
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        let mut prompt =
            PromptScreen::new_with_presentation(presentation, receiver, Instant::now());
        assert!(!prompt.original());
        let readable = draw_prompt(
            &mut Terminal::new(TestBackend::new(100, 30)).unwrap(),
            &mut prompt,
        );
        assert!(readable.contains("1 runtime context block hidden"));
        assert!(!readable.contains("SYNTHETIC_CONTEXT_BLOCK"));
        assert!(readable.contains("    let literal = \"<environment_context>literal wrapper-like prose</environment_context>\";"));
        assert!(readable.contains("let unicode"));
        assert!(
            prompt
                .body
                .lines
                .iter()
                .any(|line| line.text == "    let unicode = \"界 e\u{301} café 🚀\";")
        );
        assert!(readable.contains("<system-reminder>stays visible</system-reminder>"));
        assert!(!readable.contains("Readable form unavailable"));

        let body = &prompt.body;
        let code_rows = body
            .lines
            .iter()
            .filter(|line| line.text.contains("literal wrapper-like prose"))
            .collect::<Vec<_>>();
        assert_eq!(code_rows.len(), 1, "code must not be reflowed");
        assert!(code_rows[0].text.starts_with("    let literal"));
        let prose_rows = body.lines.iter().filter(|line| line.source == 0).count();
        assert!(prose_rows > 1, "prose must wrap");
        let readable_lines = body
            .lines
            .iter()
            .map(|line| (line.text.clone(), line.source))
            .collect::<Vec<_>>();

        prompt.key(KeyCode::Char('z'));
        assert!(prompt.original());
        let original = draw_prompt(
            &mut Terminal::new(TestBackend::new(100, 30)).unwrap(),
            &mut prompt,
        );
        assert!(original.contains("original layout"));
        assert!(original.contains("SYNTHETIC_CONTEXT_BLOCK"));
        assert!(original.contains("    let literal = \"<environment_context>literal wrapper-like prose</environment_context>\";"));
        assert!(original.contains("<system-reminder>stays visible</system-reminder>"));
        assert_eq!(prompt.body.presentation.original(), raw);
        prompt.key(KeyCode::Char('z'));
        assert!(!prompt.original());
        let _ = draw_prompt(
            &mut Terminal::new(TestBackend::new(100, 30)).unwrap(),
            &mut prompt,
        );
        assert_eq!(
            prompt
                .body
                .lines
                .iter()
                .map(|line| (line.text.clone(), line.source))
                .collect::<Vec<_>>(),
            readable_lines,
            "toggling modes must round-trip without mutating the wrap layout"
        );
        assert_eq!(prompt.body.presentation.original(), raw);
    }

    #[test]
    fn live_reader_delivery_uses_structural_readable_presentation() {
        let mut navigator = loaded(vec![request(1)]).0;
        navigator.set_layout(120);
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads");
        };
        let key = navigator.current_key().unwrap();
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        let text = "<environment_context>EXACT CONTEXT</environment_context>\nRead this request.";
        assert_eq!(
            navigator.accept_reader(epoch, key, text.into(), receiver, Instant::now()),
            PromptAccepted::Accepted
        );
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Read this request."));
        assert!(!framed.contains("Readable form unavailable"));
        assert!(!framed.contains("EXACT CONTEXT"));
        let reader = navigator.reader_ref().unwrap();
        assert!(!reader.original());
        assert_eq!(reader.hidden_context(), 1);
        navigator.key(KeyCode::Char('z'));
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("EXACT CONTEXT"));
        assert_eq!(
            navigator.reader_ref().unwrap().body.presentation.original(),
            text
        );
    }

    #[test]
    fn denied_read_stays_private_and_does_not_leave_searchable_or_painted_content() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        let PromptInput::Read { entry, epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read selected");
        };
        assert_eq!(entry.event_id, "event-3");
        let delivered_ok = delivered(&mut navigator, epoch, "PRIVATE_ALPHA_SENTINEL alpha".into());
        assert_eq!(delivered_ok, PromptAccepted::Accepted);
        assert!(draw(&mut navigator, 120, 32).contains("PRIVATE_ALPHA_SENTINEL"));
        navigator.close_reader();
        assert!(matches!(navigator.key(KeyCode::Up), PromptInput::Handled));
        let PromptInput::Read {
            epoch: denied_epoch,
            ..
        } = navigator.key(KeyCode::Enter)
        else {
            panic!("read selected");
        };
        navigator.fail_read("denied source".into());
        assert!(!navigator.reader_open());
        assert!(!navigator.read_pending());
        assert!(navigator.bodies.is_empty());
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("denied source"));
        assert!(!framed.contains("PRIVATE_ALPHA_SENTINEL"));
        // A late delivery from the superseded epoch cannot paint a body.
        assert_eq!(
            delivered(&mut navigator, denied_epoch, "LATE_DENIED_BODY".into()),
            PromptAccepted::Late(PromptLate::Superseded)
        );
        assert!(!draw(&mut navigator, 120, 32).contains("LATE_DENIED_BODY"));
        // Search only finds loaded authorized bodies; the denied/old body is
        // never searchable.
        navigator.key(KeyCode::Char('/'));
        for character in "alpha".chars() {
            navigator.key(KeyCode::Char(character));
        }
        navigator.key(KeyCode::Enter);
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("No loaded prompt matches"));
        assert!(!framed.contains("PRIVATE_ALPHA_SENTINEL"));
    }

    #[test]
    fn search_only_loaded_authorized_bodies_tracks_scope_and_escape_restores_previous_prompt() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        // Read request 2 and 3 explicitly; request 1 is never loaded.
        assert!(matches!(
            navigator.key(KeyCode::Enter),
            PromptInput::Read { .. }
        ));
        navigator.close_reader();
        let _ = navigator.open_selected_if_needed();
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read selected");
        };
        assert_eq!(
            delivered(&mut navigator, epoch, "PRIVATE_NEEDLE beta".into()),
            PromptAccepted::Accepted
        );
        // Keep request 2 as previous while Reader is focused? Close and select
        // request 2, read it, then start search from its reader.
        navigator.close_reader();
        assert!(matches!(navigator.key(KeyCode::Up), PromptInput::Handled));
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read selected");
        };
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        assert_eq!(
            delivered(&mut navigator, epoch, "alpha NEEDLE alpha".into()),
            PromptAccepted::Accepted
        );
        assert!(matches!(
            navigator.key(KeyCode::Char('/')),
            PromptInput::Handled
        ));
        assert!(navigator.search_editing());
        let edit_line = draw(&mut navigator, 120, 32);
        assert!(edit_line.contains("Search loaded prompts · this session"));
        assert!(edit_line.contains("/_"));
        for character in "needle".chars() {
            assert!(matches!(
                navigator.key(KeyCode::Char(character)),
                PromptInput::Handled
            ));
            assert!(!navigator.read_pending());
        }
        let line = draw(&mut navigator, 120, 32);
        assert!(line.contains("/needle_"));
        let entered = navigator.key(KeyCode::Enter);
        assert!(matches!(entered, PromptInput::Handled));
        assert!(navigator.search_active());
        assert!(!navigator.search_editing());
        // Matches iterate newest first: event-3 is the first match, loaded
        // from the authoritative body cache without issuing another Read.
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-3");
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("PRIVATE_NEEDLE beta"));
        assert!(framed.contains("1/2"));
        assert!(!framed.contains("alpha NEEDLE alpha"));
        let next = navigator.key(KeyCode::Char('n'));
        assert!(matches!(next, PromptInput::Handled));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("alpha NEEDLE alpha"));
        assert!(framed.contains("2/2"));
        let previous = navigator.key(KeyCode::Char('N'));
        assert!(matches!(previous, PromptInput::Handled));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-3");
        // Escape restores the previous prompt and clears the transient query.
        assert!(matches!(navigator.key(KeyCode::Esc), PromptInput::Handled));
        assert!(!navigator.search_active());
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        let restored = draw(&mut navigator, 120, 32);
        assert_eq!(
            navigator.reader_ref().unwrap().first_visible_line(),
            Some("alpha NEEDLE alpha")
        );
        assert!(restored.contains("alpha NEEDLE alpha"));
        assert!(!restored.contains("Search loaded prompts"));
        // Re-entering search starts with a cleared query.
        navigator.key(KeyCode::Char('/'));
        assert!(draw(&mut navigator, 120, 32).contains("/_"));

        // Explicit scope follows worker/turn scope.
        let mut worker_scope = scope();
        worker_scope.worker = Some("worker-a".into());
        worker_scope.turn = Some("turn-1".into());
        let mut worker = PromptNavigator::new(worker_scope);
        let token = worker.begin_load();
        let mut entry = request(1);
        entry.anchor.worker = Some("worker-a".into());
        entry.anchor.turn = Some("turn-1".into());
        assert!(worker.accept_page(token, vec![entry], PromptPageMeta::default()));
        worker.set_layout(120);
        worker.key(KeyCode::Char('/'));
        let line = draw(&mut worker, 120, 32);
        assert!(line.contains("worker turn scope"));
    }

    #[test]
    fn revocation_or_capture_change_invalidates_temporary_bodies_across_a_b_a() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        // A = event-1 body loaded, B = event-3 body loaded.
        navigator.key(KeyCode::Home);
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read A");
        };
        assert_eq!(
            delivered(&mut navigator, epoch, "OLD_A_SENTINEL".into()),
            PromptAccepted::Accepted
        );
        navigator.close_reader();
        navigator.key(KeyCode::End);
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read B");
        };
        assert_eq!(
            delivered(&mut navigator, epoch, "BODY_B".into()),
            PromptAccepted::Accepted
        );
        navigator.close_reader();
        // Revoke (or a capture-policy change) drops the temporary results.
        navigator.revoke_previews();
        assert!(navigator.bodies.is_empty());
        assert!(!navigator.reader_open());
        // A -> B -> A after revocation must not paint old content.
        navigator.key(KeyCode::Home);
        assert!(matches!(
            navigator.key(KeyCode::Enter),
            PromptInput::Read { .. }
        ));
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("Loading prompt"));
        assert!(!framed.contains("OLD_A_SENTINEL"));
        assert!(!framed.contains("BODY_B"));
        navigator.close_reader();
        navigator.set_capture(PromptCapture::Disabled);
        assert!(navigator.bodies.is_empty());
        navigator.set_capture(PromptCapture::Enabled);
        assert!(matches!(
            navigator.key(KeyCode::Enter),
            PromptInput::Read { .. }
        ));
        assert!(!draw(&mut navigator, 120, 32).contains("OLD_A_SENTINEL"));
    }

    #[test]
    fn paging_crosses_100_101_both_directions_and_states_boundary_only_when_reached() {
        let page_one = (2..=101).map(request).collect::<Vec<_>>();
        let mut navigator = PromptNavigator::new(scope());
        let token = navigator.begin_load();
        assert!(navigator.accept_page(
            token,
            page_one,
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: true,
                limited: false,
            },
        ));
        navigator.set_layout(120);
        assert!(navigator.status_line().is_empty());
        assert!(!draw(&mut navigator, 120, 32).contains("loaded ·"));
        navigator.key(KeyCode::Home);
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        assert!(matches!(
            navigator.key(KeyCode::Char('[')),
            PromptInput::LoadEarlier
        ));
        let older = navigator.begin_older().unwrap();
        assert!(navigator.accept_page(
            older,
            vec![request(1)],
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        assert_eq!(navigator.requests().len(), 101);
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        assert!(matches!(
            navigator.key(KeyCode::Char('[')),
            PromptInput::Handled
        ));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        assert!(matches!(
            navigator.key(KeyCode::Char(']')),
            PromptInput::Handled
        ));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        // Selection survives an insert arriving while the same request is selected.
        let reload = navigator.begin_load();
        let mut with_insert = (1..=101).map(request).collect::<Vec<_>>();
        with_insert.push(request(102));
        assert!(navigator.accept_page(
            reload,
            with_insert,
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        assert_eq!(navigator.status_line(), "");

        // A capped window states its boundary only after the last retained
        // page is reached, never as a whole-history total.
        let mut capped = PromptNavigator::new(scope());
        let token = capped.begin_load();
        assert!(capped.accept_page(
            token,
            (157..=256).map(request).collect(),
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: true,
                limited: true,
            },
        ));
        assert!(capped.status_line().is_empty());
        let token = capped.begin_older().unwrap();
        assert!(capped.accept_page(
            token,
            (57..=156).map(request).collect(),
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: true,
                limited: true,
            },
        ));
        assert!(capped.status_line().is_empty());
        let token = capped.begin_older().unwrap();
        assert!(capped.accept_page(
            token,
            (1..=56).map(request).collect(),
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: true,
            },
        ));
        assert!(capped.status_line().contains("Retained window cap 256"));
        assert!(!capped.status_line().contains("loaded"));
    }

    #[test]
    fn reader_navigates_backwards_across_pages_resizes_and_returns_without_duplicates() {
        let page_one = (2..=101).map(request).collect::<Vec<_>>();
        let mut navigator = PromptNavigator::new(scope());
        let token = navigator.begin_load();
        assert!(navigator.accept_page(
            token,
            page_one,
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: true,
                limited: false,
            },
        ));
        navigator.set_layout(120);
        assert!(matches!(navigator.key(KeyCode::Home), PromptInput::Handled));
        let PromptInput::Read { entry, epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads the selected prompt");
        };
        assert_eq!(entry.event_id, "event-2");
        assert_eq!(
            delivered(&mut navigator, epoch, "EVENT_TWO_BODY".into()),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("EVENT_TWO_BODY"));

        // Stepping back at the oldest loaded request loads the preceding page
        // and then opens the exact adjacent older identity.
        assert!(matches!(
            navigator.key(KeyCode::Char('[')),
            PromptInput::LoadEarlier
        ));
        let older = navigator.begin_older().expect("earlier page");
        assert!(navigator.accept_page(
            older,
            vec![request(1)],
            PromptPageMeta {
                retained_cap: Some(256),
                earlier_available: false,
                limited: false,
            },
        ));
        assert_eq!(navigator.requests().len(), 101);
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        assert!(
            !navigator.reader_open(),
            "old body must not remain across the page boundary"
        );
        let (entry, epoch) = navigator
            .open_selected_if_needed()
            .expect("adjacent older prompt opens after the page arrives");
        assert_eq!(entry.event_id, "event-1");
        assert_eq!(
            delivered(&mut navigator, epoch, "EVENT_ONE_BODY".into()),
            PromptAccepted::Accepted
        );

        // Walk forward across the whole loaded window and back again without
        // duplicates, skips or a jump to newest on refresh.
        let mut forward = vec!["event-1".to_owned()];
        for _ in 0..100 {
            let PromptInput::Read { entry, .. } = navigator.key(KeyCode::Char(']')) else {
                panic!("next loaded prompt reads its exact identity");
            };
            forward.push(entry.event_id);
        }
        assert_eq!(forward.len(), 101);
        let expected = (1..=101)
            .map(|index| format!("event-{index}"))
            .collect::<Vec<_>>();
        assert_eq!(forward, expected);
        assert_eq!(navigator.requests().len(), 101);
        let mut backward = vec!["event-101".to_owned()];
        for _ in 0..100 {
            let PromptInput::Read { entry, .. } = navigator.key(KeyCode::Char('[')) else {
                panic!("previous loaded prompt reads its exact identity");
            };
            backward.push(entry.event_id);
        }
        assert_eq!(backward, expected.iter().rev().cloned().collect::<Vec<_>>());
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");

        // Resize and return preserves the selected identity and the one body.
        navigator.key(KeyCode::Esc);
        assert!(!navigator.reader_open());
        let PromptInput::Read { entry, epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads selected oldest prompt");
        };
        assert_eq!(entry.event_id, "event-1");
        let long = format!("RESIZE_BODY_MARKER {}", "long-line-".repeat(40));
        assert_eq!(
            delivered(&mut navigator, epoch, long),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("RESIZE_BODY_MARKER"));
        assert!(draw(&mut navigator, 80, 24).contains("RESIZE_BODY_MARKER"));
        assert_eq!(navigator.focus(), PromptFocus::Reader);
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        assert!(draw(&mut navigator, 120, 32).contains("RESIZE_BODY_MARKER"));
        assert_eq!(navigator.requests().len(), 101);
        assert_eq!(navigator.focus(), PromptFocus::Reader);
        let mut seen = navigator
            .requests()
            .iter()
            .map(PromptRequest::key)
            .collect::<Vec<_>>();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 101, "no duplicate request identities");

        // A stale window response after paging leaves the selection and body
        // invalidated rather than painting old content or jumping to newest.
        navigator.set_layout(120);
        navigator.close_reader();
        navigator.key(KeyCode::Home);
        navigator.stale("checkpoint moved");
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        assert!(navigator.status_line().contains("checkpoint moved"));
        assert!(!draw(&mut navigator, 120, 32).contains("RESIZE_BODY_MARKER"));
        assert!(navigator.bodies.is_empty());
        assert!(navigator.layouts.entries.borrow().is_empty());
    }

    #[test]
    fn layout_cache_reuses_authorized_identity_width_and_mode_and_invalidates_on_revoke() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        let body = format!(
            "AUTHORIZED_BODY_SENTINEL {}\n```rust\n    let code = \"CACHE_CODE_SENTINEL\";\n```",
            "wrapped prose segment ".repeat(50)
        );
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads latest");
        };
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-3");
        assert_eq!(
            delivered(&mut navigator, epoch, body.clone()),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("AUTHORIZED_BODY_SENTINEL"));
        let after_first = navigator.layouts.builds.get();
        assert_eq!(after_first, 1, "one readable layout built");
        let readable_lines = navigator
            .reader_ref()
            .unwrap()
            .body
            .lines
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>();
        assert!(
            readable_lines.len() > 4,
            "long prose wraps while code keeps its line"
        );
        assert!(
            readable_lines
                .iter()
                .any(|line| line.contains("CACHE_CODE_SENTINEL"))
        );

        // Same identity, width and mode reuses the layout without reflow.
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_first);
        // Switching to original layout builds once; returning to readable and
        // back to original both reuse cached layouts.
        navigator.key(KeyCode::Char('z'));
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_first + 1);
        navigator.key(KeyCode::Char('z'));
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_first + 1);
        navigator.key(KeyCode::Char('z'));
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_first + 1);
        navigator.key(KeyCode::Char('z'));
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_first + 1);

        // Narrow width builds once and returning to the prior width is cached.
        draw(&mut navigator, 80, 24);
        let after_narrow = navigator.layouts.builds.get();
        assert_eq!(after_narrow, after_first + 2);
        let narrow_lines = navigator.reader_ref().unwrap().body.lines.len();
        assert!(narrow_lines > readable_lines.len());
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_narrow);
        assert_eq!(
            navigator.reader_ref().unwrap().body.lines.len(),
            readable_lines.len()
        );

        // A different authorized identity does not share A's layout.
        navigator.close_reader();
        navigator.key(KeyCode::Up);
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-2");
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads selected");
        };
        assert_eq!(
            delivered(&mut navigator, epoch, body.clone()),
            PromptAccepted::Accepted
        );
        draw(&mut navigator, 120, 32);
        let after_b = navigator.layouts.builds.get();
        assert_eq!(after_b, after_narrow + 1);

        // Returning to A reuses A's authorized layout, not B's.
        navigator.close_reader();
        navigator.key(KeyCode::Down);
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads selected");
        };
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-3");
        assert_eq!(
            delivered(&mut navigator, epoch, body.clone()),
            PromptAccepted::Accepted
        );
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_b);

        // Revocation/authorization change drops cached layouts; re-reading the
        // same identity must rebuild and never paint the old body meanwhile.
        navigator.revoke_previews();
        assert!(navigator.layouts.entries.borrow().is_empty());
        assert!(navigator.bodies.is_empty());
        assert!(!draw(&mut navigator, 120, 32).contains("AUTHORIZED_BODY_SENTINEL"));
        let PromptInput::Read { epoch, .. } = navigator.key(KeyCode::Enter) else {
            panic!("revoked body requires fresh read");
        };
        assert!(!draw(&mut navigator, 120, 32).contains("AUTHORIZED_BODY_SENTINEL"));
        assert_eq!(
            delivered(&mut navigator, epoch, body),
            PromptAccepted::Accepted
        );
        draw(&mut navigator, 120, 32);
        assert_eq!(navigator.layouts.builds.get(), after_b + 1);
    }

    #[test]
    fn unavailable_readable_presentation_reports_one_reason_and_stale_clears_layouts() {
        let mut navigator = loaded(vec![request(1)]).0;
        navigator.set_layout(120);
        let PromptInput::Read { epoch, entry, .. } = navigator.key(KeyCode::Enter) else {
            panic!("Enter reads");
        };
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            navigator.accept_reader_presentation(
                epoch,
                (entry.event_id, entry.revision),
                PromptPresentation::normalized("RAW_CAPTURED_BODY".into(), None, 1, false),
                receiver,
                Instant::now(),
            ),
            PromptAccepted::Accepted
        );
        let original = draw(&mut navigator, 120, 32);
        assert!(original.contains("RAW_CAPTURED_BODY"));
        assert!(!original.contains("Readable form unavailable"));
        navigator.key(KeyCode::Char('z'));
        let framed = draw(&mut navigator, 120, 32);
        assert_eq!(
            framed.matches("Readable form unavailable").count(),
            1,
            "{framed}"
        );
        assert!(framed.contains("Press z for the captured text."));
        assert!(!framed.contains("RAW_CAPTURED_BODY"));
        // A stale source invalidates both the temporary body/layout cache and
        // any readable mode; the selected identity remains for orientation.
        navigator.stale("source changed");
        assert!(navigator.bodies.is_empty());
        assert!(navigator.layouts.entries.borrow().is_empty());
        assert!(!navigator.reader_open());
        let framed = draw(&mut navigator, 120, 32);
        assert!(!framed.contains("RAW_CAPTURED_BODY"));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        let PromptInput::Read { entry, .. } = navigator.key(KeyCode::Enter) else {
            panic!("stale readable selection requires a fresh verified read");
        };
        assert_eq!(entry.event_id, "event-1");
    }

    #[test]
    fn fast_switches_and_stale_replies_keep_one_correct_body_at_resize() {
        let mut navigator = loaded((1..=3).map(request).collect()).0;
        navigator.set_layout(120);
        let long = |marker: &str| {
            format!(
                "{marker} {}",
                "long line segment to exercise wrapping without stale paint ".repeat(20)
            )
        };
        let PromptInput::Read { epoch: epoch_a, .. } = navigator.key(KeyCode::Enter) else {
            panic!("read A");
        };
        assert_eq!(
            delivered(&mut navigator, epoch_a, long("BODY_A_MARKER")),
            PromptAccepted::Accepted
        );
        assert!(draw(&mut navigator, 120, 32).contains("BODY_A_MARKER"));
        // Fast switch A -> B -> C; superseded replies arrive late and must not
        // replace the one body for the current identity.
        let PromptInput::Read { epoch: epoch_b, .. } = navigator.key(KeyCode::Char('[')) else {
            panic!("read B");
        };
        let PromptInput::Read { epoch: epoch_c, .. } = navigator.key(KeyCode::Char('[')) else {
            panic!("read C");
        };
        assert_ne!(epoch_a, epoch_b);
        assert_ne!(epoch_b, epoch_c);
        let key_b = ("event-2".into(), 0);
        let key_a = ("event-3".into(), 0);
        let (_d1, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            navigator.accept_reader_presentation(
                epoch_b,
                key_b,
                PromptPresentation::captured(long("STALE_B_MARKER")),
                receiver,
                Instant::now(),
            ),
            PromptAccepted::Late(PromptLate::Superseded)
        );
        let (_d2, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            navigator.accept_reader_presentation(
                epoch_a,
                key_a,
                PromptPresentation::captured(long("STALE_A_MARKER")),
                receiver,
                Instant::now(),
            ),
            PromptAccepted::Late(PromptLate::Superseded)
        );
        assert_eq!(
            delivered(&mut navigator, epoch_c, long("CURRENT_C_MARKER")),
            PromptAccepted::Accepted
        );
        let framed = draw(&mut navigator, 120, 32);
        assert!(framed.contains("CURRENT_C_MARKER"));
        assert!(!framed.contains("STALE_A_MARKER"));
        assert!(!framed.contains("STALE_B_MARKER"));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
        assert!(draw(&mut navigator, 80, 24).contains("CURRENT_C_MARKER"));
        assert!(draw(&mut navigator, 120, 32).contains("CURRENT_C_MARKER"));
        assert!(!draw(&mut navigator, 120, 32).contains("STALE_A_MARKER"));
        assert_eq!(navigator.selected_request().unwrap().event_id, "event-1");
    }

    #[test]
    #[ignore = "timing fixture: run with --ignored --nocapture"]
    fn prompt_dispatch_wrap_and_paint_timing_proxy() {
        use std::time::Instant;
        let entries = (1..=256)
            .map(|index| {
                let mut entry = request(index);
                entry.title = None;
                entry
            })
            .collect::<Vec<_>>();
        let mut navigator = loaded(entries).0;
        navigator.set_layout(120);
        let first = Instant::now();
        let _ = draw(&mut navigator, 120, 32);
        println!(
            "prompt_timing_ui phase=index_first_paint_120_ms={:.3} prompts=256 terminal=false",
            first.elapsed().as_secs_f64() * 1000.0
        );
        let mut paint = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let _ = draw(&mut navigator, 120, 32);
            paint.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        println!(
            "prompt_timing_ui phase=index_cached_paint_120_ms samples={paint:?} terminal=false"
        );
        let mut dispatch = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..100 {
                navigator.key(KeyCode::Down);
            }
            dispatch.push(start.elapsed().as_secs_f64() * 1000.0 / 100.0);
        }
        println!(
            "prompt_timing_ui phase=index_selection_key_dispatch_ms samples={dispatch:?} terminal=false"
        );

        let long = format!(
            "<environment_context>SYNTHETIC_TIMING_CONTEXT</environment_context>\n\
             {}\n\n```rust\n{}\n```\n{}",
            "prose with enough synthetic words to wrap across the reading column cleanly. "
                .repeat(24),
            (0..30)
                .map(|index| format!("    let timing_line_{index:02} = \"synthetic code\";"))
                .collect::<Vec<_>>()
                .join("\n"),
            "final paragraph ".repeat(20),
        );
        let presentation = PromptPresentation::captured(long.clone());
        let mut wrap = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let body =
                PromptBody::new(PromptPresentation::captured(long.clone()), PromptKind::User);
            let lines = body.build(120);
            assert!(!lines.is_empty());
            wrap.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        println!("prompt_timing_ui phase=wrap_code_preserving_ms samples={wrap:?} terminal=false");

        let mut reader_nav = loaded(vec![request(1)]).0;
        reader_nav.set_layout(120);
        let PromptInput::Read { epoch, .. } = reader_nav.key(KeyCode::Enter) else {
            panic!("Enter reads");
        };
        let key = reader_nav.current_key().unwrap();
        let (_delivery, receiver) = prompt_channel(PromptKind::User);
        assert_eq!(
            reader_nav.accept_reader_presentation(
                epoch,
                key,
                presentation,
                receiver,
                Instant::now(),
            ),
            PromptAccepted::Accepted
        );
        let start = Instant::now();
        let _ = draw(&mut reader_nav, 120, 32);
        let first_body = start.elapsed().as_secs_f64() * 1000.0;
        let mut body_paint = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let _ = draw(&mut reader_nav, 120, 32);
            body_paint.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        let mut body_resize = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let _ = draw(&mut reader_nav, 80, 24);
            body_resize.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        println!(
            "prompt_timing_ui phase=reader_first_paint_120_ms={first_body:.3} cached_paint_120_ms samples={body_paint:?} reflow_paint_80_ms samples={body_resize:?} terminal=false"
        );
    }

    trait Handled {
        fn is_handled(&self) -> bool;
    }

    impl Handled for PromptInput {
        fn is_handled(&self) -> bool {
            matches!(self, Self::Handled | Self::Read { .. })
        }
    }
}
