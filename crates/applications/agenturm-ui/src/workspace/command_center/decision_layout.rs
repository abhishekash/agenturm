//! Composable, responsive decision-first Home layout.
//!
//! This module is presentation only. Callers supply typed rows built from safe
//! display labels (task, project, runtime, worker name, reason, one typed
//! action and recorded facts) keyed by the exact owner identity. Raw source,
//! session and worker identifiers never appear in ordinary rendering; paths
//! and identifier-shaped project/runtime tokens are reduced to safe labels.
//!
//! Sections are hidden when empty. At compact sizes a row shows the task,
//! its primary reason and the complete critical action. At wide sizes the
//! selected task summary is shown beside the list. Provenance (notes and
//! technical references) is never painted here; it stays behind the `#`
//! action hinted in the footer and summary.

// This isolated feature module is wired into the shared shell by the
// integration owner; keep its typed API lint-clean until that pass lands.
#![allow(dead_code)]

use crate::evidence_inbox::InboxOwnerKey;
use crate::{components, surface, theme};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::collections::{BTreeMap, BTreeSet};
use unicode_width::UnicodeWidthStr;

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;
/// Below this width/height the selected summary would steal too much space
/// from the task rows; the compact list exposes the reason and action itself.
const WIDE_MIN_WIDTH: u16 = 110;
const WIDE_MIN_HEIGHT: u16 = 24;
const WIDE_LIST_BASE: u16 = 65;
/// Cells guaranteed to the reason before an inline critical action may take
/// the remaining row width. Actions are never clipped.
const MIN_REASON_CELLS: usize = 12;
const MAX_TOKEN_CELLS: usize = 24;
const TASK_FALLBACK: &str = "Recorded run";
const REASON_FALLBACK: &str = "No reason recorded";
const ACTION_FALLBACK: &str = "Open";
const ACTION_KEY_FALLBACK: &str = "Enter";
const RUNTIME_FALLBACK: &str = "Unknown runtime";
const EMPTY_FALLBACK: &str = "No sessions discovered";

/// The four sections a decision-first Home can compose, in preferred order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionSectionKind {
    NeedsResponse,
    Working,
    ReadyForReview,
    RecentlyFinished,
}

impl DecisionSectionKind {
    pub const PREFERRED_ORDER: [Self; 4] = [
        Self::NeedsResponse,
        Self::Working,
        Self::ReadyForReview,
        Self::RecentlyFinished,
    ];

    /// Operator-facing vocabulary. "Needs a response" names the wait plainly
    /// and avoids an ambiguous all-purpose "Ready".
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsResponse => "Needs a response",
            Self::Working => "Working",
            Self::ReadyForReview => "Ready for review",
            Self::RecentlyFinished => "Recently finished",
        }
    }

    fn heading_style(self) -> Style {
        let style = match self {
            Self::NeedsResponse => theme::status("needs you"),
            Self::Working => theme::status("working"),
            Self::ReadyForReview => theme::status("ready"),
            Self::RecentlyFinished => theme::foreground(theme::palette().text),
        };
        style.add_modifier(Modifier::BOLD)
    }
}

/// One typed, already-safe row input. Public fields make integration from a
/// page projection direct; the builder methods are optional sugar.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecisionRow {
    /// Exact owner identity. Used for selection/navigation only; never shown.
    pub key: InboxOwnerKey,
    /// Safe task title. UUID/identifier-shaped or empty titles derive a
    /// project/runtime/start label, falling back to "Recorded run".
    pub task: String,
    /// Safe project label. Raw paths are reduced to the final component.
    pub project: Option<String>,
    /// Safe runtime display label. Raw source identifiers become "Unknown runtime".
    pub runtime: String,
    /// Optional safe worker display name (never a raw worker identifier).
    pub worker: Option<String>,
    /// Primary plain-language reason. Shown on the row without opening anything.
    pub reason: String,
    /// One critical action label. Never clipped.
    pub action: String,
    /// Keyboard key/template that activates the action (for example "Enter").
    pub action_key: String,
    /// Optional lifecycle fact, kept separate from verification.
    pub lifecycle: Option<String>,
    /// Optional verification fact, kept separate from lifecycle.
    pub verification: Option<String>,
    /// Optional recorded human time. Never a fabricated current-time value.
    pub recorded_time: Option<String>,
    /// Optional coverage/freshness note for this row.
    pub coverage: Option<String>,
}

impl DecisionRow {
    pub fn new(key: InboxOwnerKey, task: impl Into<String>) -> Self {
        Self {
            key,
            task: task.into(),
            ..Self::default()
        }
    }

    pub fn with_project(mut self, project: Option<&str>) -> Self {
        self.project = project.map(str::to_owned);
        self
    }

    pub fn with_runtime(mut self, runtime: impl Into<String>) -> Self {
        self.runtime = runtime.into();
        self
    }

    pub fn with_worker(mut self, worker: Option<&str>) -> Self {
        self.worker = worker.map(str::to_owned);
        self
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = reason.into();
        self
    }

    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.action = action.into();
        self
    }

    pub fn with_action_key(mut self, action_key: impl Into<String>) -> Self {
        self.action_key = action_key.into();
        self
    }

    pub fn with_lifecycle(mut self, lifecycle: impl Into<String>) -> Self {
        self.lifecycle = Some(lifecycle.into());
        self
    }

    pub fn with_verification(mut self, verification: impl Into<String>) -> Self {
        self.verification = Some(verification.into());
        self
    }

    pub fn with_recorded_time(mut self, recorded_time: impl Into<String>) -> Self {
        self.recorded_time = Some(recorded_time.into());
        self
    }

    pub fn with_coverage(mut self, coverage: impl Into<String>) -> Self {
        self.coverage = Some(coverage.into());
        self
    }
}

/// One composable section. Empty sections are omitted by `DecisionHome`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionSection {
    pub kind: DecisionSectionKind,
    pub rows: Vec<DecisionRow>,
}

impl Default for DecisionSection {
    fn default() -> Self {
        Self {
            kind: DecisionSectionKind::NeedsResponse,
            rows: Vec::new(),
        }
    }
}

impl DecisionSection {
    pub fn new(kind: DecisionSectionKind, rows: Vec<DecisionRow>) -> Self {
        Self { kind, rows }
    }
}

/// Optional chrome text supplied by the caller. `source` is a safe live/saved
/// label (never a source key); notices are single muted lines, not panels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionChrome<'a> {
    pub source: &'a str,
    pub message: Option<&'a str>,
    pub notice: Option<&'a str>,
    pub empty: Option<&'a str>,
}

impl<'a> DecisionChrome<'a> {
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }
}

/// Pure navigation viewport over the flattened rows. Selection can be owned by
/// the caller's navigation model; `select_key` preserves it by exact owner.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionLayoutState {
    pub selected: usize,
    pub offset: usize,
}

impl DecisionLayoutState {
    /// Select an exact owner if it is still present. Returns whether found.
    pub fn select_key(&mut self, home: &DecisionHome, key: &InboxOwnerKey) -> bool {
        if let Some(index) = home.index_of(key) {
            self.selected = index;
            true
        } else {
            false
        }
    }

    pub fn selected_key<'a>(&self, home: &'a DecisionHome) -> Option<&'a InboxOwnerKey> {
        home.key_at(self.selected)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct StagedRow {
    key: InboxOwnerKey,
    task: String,
    project: Option<String>,
    runtime: String,
    worker: Option<String>,
    reason: String,
    action: String,
    action_key: String,
    lifecycle: Option<String>,
    verification: Option<String>,
    recorded_time: Option<String>,
    coverage: Option<String>,
}

impl StagedRow {
    fn from_input(input: DecisionRow) -> Self {
        let key = input.key;
        let project = input
            .project
            .as_deref()
            .and_then(|project| safe_project(project, &key));
        let runtime = safe_runtime(&input.runtime, &key);
        let worker = input
            .worker
            .as_deref()
            .and_then(|worker| safe_worker(worker, &key));
        let recorded_time = optional_copy(input.recorded_time.as_deref(), &key);
        let task = safe_task(&input.task, &key).unwrap_or_else(|| {
            derived_task_label(project.as_deref(), &runtime, recorded_time.as_deref())
        });
        Self {
            task,
            project,
            runtime,
            worker,
            reason: safe_copy(&input.reason, &key, REASON_FALLBACK),
            action: safe_copy(&input.action, &key, ACTION_FALLBACK),
            action_key: safe_copy(&input.action_key, &key, ACTION_KEY_FALLBACK),
            lifecycle: optional_copy(input.lifecycle.as_deref(), &key),
            verification: optional_copy(input.verification.as_deref(), &key),
            recorded_time,
            coverage: optional_copy(input.coverage.as_deref(), &key),
            key,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PresentedRow {
    key: InboxOwnerKey,
    task: String,
    disambiguator: Option<String>,
    owner_line: String,
    reason: String,
    action: String,
    action_key: String,
    lifecycle: Option<String>,
    verification: Option<String>,
    recorded_time: Option<String>,
    coverage: Option<String>,
}

impl PresentedRow {
    fn task_display(&self) -> String {
        match &self.disambiguator {
            Some(suffix) => format!("{} · {suffix}", self.task),
            None => self.task.clone(),
        }
    }

    fn action_label(&self) -> String {
        format!("{} {}", self.action_key, self.action)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PresentedSection {
    kind: DecisionSectionKind,
    rows: Vec<PresentedRow>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FlatRef {
    section: usize,
    row: usize,
}

/// Safe read-only description of one resolved row for navigation and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecisionRowInfo<'a> {
    pub key: &'a InboxOwnerKey,
    pub section: DecisionSectionKind,
    pub task: &'a str,
    pub context: &'a str,
    pub reason: &'a str,
    pub action: &'a str,
    pub action_key: &'a str,
    pub recorded_time: Option<&'a str>,
    pub lifecycle: Option<&'a str>,
    pub verification: Option<&'a str>,
    pub coverage: Option<&'a str>,
}

/// Resolved, sanitized Home model. Sections with no rows never enter the
/// model and duplicate task titles are given safe project/runtime (or
/// deterministic ordinal) disambiguation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecisionHome {
    sections: Vec<PresentedSection>,
    flat: Vec<FlatRef>,
}

impl DecisionHome {
    /// Compose sections in the caller's order; empty sections are hidden.
    pub fn new(sections: impl IntoIterator<Item = DecisionSection>) -> Self {
        let mut staged_sections: Vec<(DecisionSectionKind, Vec<StagedRow>)> = Vec::new();
        for section in sections {
            if section.rows.is_empty() {
                continue;
            }
            let rows = section
                .rows
                .into_iter()
                .map(StagedRow::from_input)
                .collect::<Vec<_>>();
            staged_sections.push((section.kind, rows));
        }
        let mut positions: Vec<(usize, usize)> = Vec::new();
        for (section_index, (_, rows)) in staged_sections.iter().enumerate() {
            for row_index in 0..rows.len() {
                positions.push((section_index, row_index));
            }
        }
        let mut disambiguators = vec![None; positions.len()];
        if positions.len() > 1 {
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (global, &(section_index, row_index)) in positions.iter().enumerate() {
                let task = &staged_sections[section_index].1[row_index].task;
                groups.entry(task.to_lowercase()).or_default().push(global);
            }
            for indices in groups.values().filter(|group| group.len() > 1) {
                let projects = indices
                    .iter()
                    .map(|&global| {
                        let (section_index, row_index) = positions[global];
                        staged_sections[section_index].1[row_index]
                            .project
                            .as_deref()
                    })
                    .collect::<Vec<_>>();
                let runtimes = indices
                    .iter()
                    .map(|&global| {
                        let (section_index, row_index) = positions[global];
                        staged_sections[section_index].1[row_index].runtime.as_str()
                    })
                    .collect::<Vec<_>>();
                let workers = indices
                    .iter()
                    .map(|&global| {
                        let (section_index, row_index) = positions[global];
                        staged_sections[section_index].1[row_index]
                            .worker
                            .as_deref()
                    })
                    .collect::<Vec<_>>();
                let project_distinct = distinct_values(projects.iter().copied());
                let runtime_distinct = distinct_values(runtimes.iter().copied());
                let worker_distinct = distinct_values(workers.iter().copied());
                let provisional = (0..indices.len())
                    .map(|position| {
                        let mut tokens = Vec::new();
                        if project_distinct && let Some(project) = projects[position] {
                            tokens.push(project.to_owned());
                        }
                        if runtime_distinct {
                            tokens.push(runtimes[position].to_owned());
                        }
                        if worker_distinct && let Some(worker) = workers[position] {
                            tokens.push(worker.to_owned());
                        }
                        tokens.join(" · ")
                    })
                    .collect::<Vec<_>>();
                let mut by_suffix: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                for (position, suffix) in provisional.into_iter().enumerate() {
                    by_suffix.entry(suffix).or_default().push(position);
                }
                for (suffix, members) in by_suffix {
                    if members.len() > 1 {
                        let count = members.len();
                        for (ordinal, &member) in members.iter().enumerate() {
                            let ordinal_label = format!("{} of {count}", ordinal + 1);
                            let label = if suffix.is_empty() {
                                ordinal_label
                            } else {
                                format!("{suffix} · {ordinal_label}")
                            };
                            disambiguators[indices[member]] = Some(label);
                        }
                    } else if !suffix.is_empty() {
                        disambiguators[indices[members[0]]] = Some(suffix);
                    }
                }
            }
        }

        let mut sections = Vec::with_capacity(staged_sections.len());
        let mut flat = Vec::with_capacity(positions.len());
        let mut global = 0;
        for (section_index, (kind, rows)) in staged_sections.into_iter().enumerate() {
            let mut presented = Vec::with_capacity(rows.len());
            for row in rows {
                let disambiguator = disambiguators[global].take();
                let owner_line =
                    owner_line(row.project.as_deref(), &row.runtime, row.worker.as_deref());
                presented.push(PresentedRow {
                    key: row.key,
                    task: row.task,
                    disambiguator,
                    owner_line,
                    reason: row.reason,
                    action: row.action,
                    action_key: row.action_key,
                    lifecycle: row.lifecycle,
                    verification: row.verification,
                    recorded_time: row.recorded_time,
                    coverage: row.coverage,
                });
                flat.push(FlatRef {
                    section: section_index,
                    row: presented.len() - 1,
                });
                global += 1;
            }
            sections.push(PresentedSection {
                kind,
                rows: presented,
            });
        }
        Self { sections, flat }
    }

    /// Compose the four preferred sections without requiring the caller to
    /// build section wrappers. Empty groups drop out.
    pub fn compose(
        needs_response: Vec<DecisionRow>,
        working: Vec<DecisionRow>,
        ready_for_review: Vec<DecisionRow>,
        recently_finished: Vec<DecisionRow>,
    ) -> Self {
        Self::new(
            [
                (DecisionSectionKind::NeedsResponse, needs_response),
                (DecisionSectionKind::Working, working),
                (DecisionSectionKind::ReadyForReview, ready_for_review),
                (DecisionSectionKind::RecentlyFinished, recently_finished),
            ]
            .into_iter()
            .map(|(kind, rows)| DecisionSection::new(kind, rows)),
        )
    }

    pub fn len(&self) -> usize {
        self.flat.len()
    }

    pub fn is_empty(&self) -> bool {
        self.flat.is_empty()
    }

    pub fn index_of(&self, key: &InboxOwnerKey) -> Option<usize> {
        self.flat.iter().position(|flat| {
            let row = &self.sections[flat.section].rows[flat.row];
            &row.key == key
        })
    }

    pub fn key_at(&self, index: usize) -> Option<&InboxOwnerKey> {
        let flat = self.flat.get(index)?;
        Some(&self.sections[flat.section].rows[flat.row].key)
    }

    pub fn row(&self, index: usize) -> Option<DecisionRowInfo<'_>> {
        let flat = self.flat.get(index)?;
        let section = &self.sections[flat.section];
        let row = &section.rows[flat.row];
        Some(DecisionRowInfo {
            key: &row.key,
            section: section.kind,
            task: &row.task,
            context: &row.owner_line,
            reason: &row.reason,
            action: &row.action,
            action_key: &row.action_key,
            recorded_time: row.recorded_time.as_deref(),
            lifecycle: row.lifecycle.as_deref(),
            verification: row.verification.as_deref(),
            coverage: row.coverage.as_deref(),
        })
    }

    fn presented_row(&self, index: usize) -> Option<&PresentedRow> {
        let flat = self.flat.get(index)?;
        Some(&self.sections[flat.section].rows[flat.row])
    }
}

fn distinct_values<T: Ord>(values: impl Iterator<Item = T>) -> bool {
    let mut seen = BTreeSet::new();
    for value in values {
        seen.insert(value);
        if seen.len() > 1 {
            return true;
        }
    }
    false
}

fn owner_line(project: Option<&str>, runtime: &str, worker: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for part in [project, Some(runtime), worker].into_iter().flatten() {
        let part = part.trim();
        if part.is_empty()
            || parts
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(part))
        {
            continue;
        }
        parts.push(part.to_owned());
    }
    if parts.is_empty() {
        RUNTIME_FALLBACK.to_owned()
    } else {
        parts.join(" · ")
    }
}

fn clean(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let visible = crate::visible_text(&collapsed);
    let trimmed = visible.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn key_tokens(key: &InboxOwnerKey) -> impl Iterator<Item = &str> {
    [
        Some(key.source_id.as_str()),
        Some(key.session_id.as_str()),
        key.worker_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|token| !token.is_empty())
}

fn redact_key(text: String, key: &InboxOwnerKey) -> String {
    let mut redacted = text;
    for token in key_tokens(key) {
        if token.chars().count() >= 4 {
            redacted = redacted.replace(token, "…");
        }
    }
    redacted
}

fn key_matches(text: &str, key: &InboxOwnerKey) -> bool {
    key_tokens(key).any(|token| token == text)
}

fn looks_like_raw_id(text: &str) -> bool {
    crate::display_title::uuid(text.as_bytes())
        || matches!(text.len(), 32 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_task(raw: &str, key: &InboxOwnerKey) -> Option<String> {
    let cleaned = clean(raw)?;
    let titled = crate::human_task_title(&cleaned).trim().to_owned();
    let redacted = redact_key(titled, key);
    let token = redacted.trim();
    if token.is_empty()
        || token == "…"
        || looks_like_raw_id(token)
        || key_matches(token, key)
        || token == "Unnamed task"
        || token == "Generated file"
        || token.eq_ignore_ascii_case("Untitled task")
        || token.eq_ignore_ascii_case(TASK_FALLBACK)
    {
        return None;
    }
    Some(token.to_owned())
}

/// Safe project/runtime/start-derived label for an anonymous run. An explicit
/// admitted title always wins; this never emits an "Untitled task" counter.
fn derived_task_label(project: Option<&str>, runtime: &str, recorded_time: Option<&str>) -> String {
    let project = project.map(str::trim).filter(|value| {
        !value.is_empty()
            && !value.contains(['/', '\\'])
            && !value.chars().any(char::is_control)
            && !value.eq_ignore_ascii_case("Unknown runtime")
            && !value.eq_ignore_ascii_case(TASK_FALLBACK)
    });
    let runtime = runtime.trim();
    let runtime_known = !runtime.is_empty()
        && !runtime.eq_ignore_ascii_case("Unknown runtime")
        && !runtime.eq_ignore_ascii_case(TASK_FALLBACK);
    let mut label = match (project, runtime_known) {
        (Some(project), true) => format!("{project} · {runtime}"),
        (Some(project), false) => project.to_owned(),
        (None, true) => format!("{runtime} run"),
        (None, false) => TASK_FALLBACK.to_owned(),
    };
    if let Some(time) = recorded_time
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        label.push_str(" · ");
        label.push_str(time);
    }
    label
}

fn safe_project(raw: &str, key: &InboxOwnerKey) -> Option<String> {
    let cleaned = clean(raw)?;
    let basename = if cleaned.contains(['/', '\\']) {
        cleaned
            .rsplit(['/', '\\'])
            .find(|part| !part.trim().is_empty())?
            .trim()
            .to_owned()
    } else {
        cleaned
    };
    let redacted = redact_key(basename, key);
    let token = redacted.trim();
    if token.is_empty() || token == "…" || looks_like_raw_id(token) || key_matches(token, key) {
        return None;
    }
    Some(theme::clip_cells(token, MAX_TOKEN_CELLS))
}

fn safe_runtime(raw: &str, key: &InboxOwnerKey) -> String {
    let Some(cleaned) = clean(raw) else {
        return RUNTIME_FALLBACK.to_owned();
    };
    let redacted = redact_key(cleaned, key);
    let token = redacted.trim();
    if token.is_empty()
        || token == "…"
        || looks_like_raw_id(token)
        || token.contains(['/', '\\'])
        || token.starts_with("harness.")
        || token.starts_with("otlp.")
        || key_matches(token, key)
    {
        return RUNTIME_FALLBACK.to_owned();
    }
    theme::clip_cells(token, MAX_TOKEN_CELLS.saturating_sub(4))
}

fn safe_worker(raw: &str, key: &InboxOwnerKey) -> Option<String> {
    let cleaned = clean(raw)?;
    let redacted = redact_key(cleaned, key);
    let token = redacted.trim();
    if token.is_empty()
        || token == "…"
        || looks_like_raw_id(token)
        || token.contains(['/', '\\'])
        || key_matches(token, key)
    {
        return None;
    }
    Some(theme::clip_cells(token, MAX_TOKEN_CELLS))
}

fn safe_copy(raw: &str, key: &InboxOwnerKey, fallback: &str) -> String {
    let Some(cleaned) = clean(raw) else {
        return fallback.to_owned();
    };
    let redacted = redact_key(cleaned, key);
    let token = redacted.trim();
    if token.is_empty() || token == "…" || key_matches(token, key) {
        fallback.to_owned()
    } else {
        token.to_owned()
    }
}

fn optional_copy(raw: Option<&str>, key: &InboxOwnerKey) -> Option<String> {
    let cleaned = raw.and_then(clean)?;
    let redacted = redact_key(cleaned, key);
    let token = redacted.trim();
    if token.is_empty() || token == "…" || key_matches(token, key) {
        None
    } else {
        Some(token.to_owned())
    }
}

fn is_wide(area: Rect) -> bool {
    area.width >= WIDE_MIN_WIDTH && area.height >= WIDE_MIN_HEIGHT
}

/// Render the responsive Home layout. Updates `state.offset` so the selected
/// row and its section heading remain fully visible; every row stays
/// reachable by changing `state.selected` (or calling `select_key`).
pub fn draw(
    frame: &mut Frame,
    home: &DecisionHome,
    state: &mut DecisionLayoutState,
    chrome: DecisionChrome<'_>,
) {
    let full = frame.area();
    if full.width < MIN_WIDTH || full.height < MIN_HEIGHT {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    if home.is_empty() {
        state.selected = 0;
        state.offset = 0;
    } else {
        state.selected = state.selected.min(home.len() - 1);
    }
    frame.render_widget(
        Block::default().style(surface(theme::palette().canvas)),
        full,
    );
    let header = Rect::new(full.x, full.y, full.width, 1);
    draw_header(frame, header, home, state, chrome);
    let footer = Rect::new(full.x, full.y + full.height - 1, full.width, 1);
    let notice = chrome.message.or(chrome.notice).and_then(clean);
    let notice_height = u16::from(notice.is_some());
    if let Some(notice) = notice.as_deref() {
        let row = Rect::new(full.x, full.y + 1, full.width, 1);
        let text = theme::clip_cells(notice, usize::from(full.width));
        frame.render_widget(Paragraph::new(text).style(theme::muted()), row);
    }
    draw_footer(frame, footer, home);
    let body = Rect::new(
        full.x,
        full.y + 1 + notice_height,
        full.width,
        full.height.saturating_sub(2 + notice_height),
    );
    if home.is_empty() {
        let empty = chrome
            .empty
            .and_then(clean)
            .unwrap_or_else(|| EMPTY_FALLBACK.to_owned());
        if body.height > 0 {
            let text = theme::clip_cells(&format!("  {empty}"), usize::from(body.width));
            frame.render_widget(
                Paragraph::new(text).style(theme::muted()),
                Rect::new(body.x, body.y, body.width, 1),
            );
        }
        return;
    }
    if is_wide(full) {
        let list_width = WIDE_LIST_BASE + full.width.saturating_sub(120) / 2;
        let [list, summary] = components::columns(frame, body, Constraint::Length(list_width));
        render_list(frame, list, home, state);
        let selected = state.selected.min(home.len() - 1);
        if let Some(row) = home.presented_row(selected) {
            draw_summary(frame, summary, row);
        }
    } else {
        render_list(frame, body, home, state);
    }
}

fn draw_header(
    frame: &mut Frame,
    area: Rect,
    home: &DecisionHome,
    state: &DecisionLayoutState,
    chrome: DecisionChrome<'_>,
) {
    let brand = super::brand_line(" Home");
    let brand_width = brand.width() as u16;
    let [identity, status_area] =
        Layout::horizontal([Constraint::Length(brand_width), Constraint::Fill(1)]).areas(area);
    frame.render_widget(Paragraph::new(brand), identity);
    let mut parts = Vec::new();
    if let Some(source) = clean(chrome.source) {
        parts.push(source);
    }
    if !home.is_empty() {
        parts.push(format!("{} / {}", state.selected + 1, home.len()));
    }
    if !parts.is_empty() {
        let status = parts.join(" · ");
        let text = theme::clip_cells(&status, usize::from(status_area.width.saturating_sub(1)));
        frame.render_widget(
            Paragraph::new(text).right_aligned().style(theme::muted()),
            status_area,
        );
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, home: &DecisionHome) {
    let pairs: &[(&str, &str)] = if home.is_empty() {
        &[(":", "palette"), ("?", "help")]
    } else {
        &[
            ("↑↓", "move"),
            ("Enter", "open"),
            ("#", "references"),
            ("?", "help"),
        ]
    };
    let line = components::hints(area, pairs, |_, _| {});
    frame.render_widget(Paragraph::new(line).style(theme::footer()), area);
}

fn heading_line(section: &PresentedSection) -> Line<'static> {
    Line::styled(
        format!(" {} · {}", section.kind.label(), section.rows.len()),
        section.kind.heading_style(),
    )
}

struct WindowPlan {
    lines: Vec<Line<'static>>,
    included_selected: bool,
}

fn build_window(
    home: &DecisionHome,
    width: usize,
    height: usize,
    start: usize,
    selected: usize,
) -> WindowPlan {
    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut previous_section: Option<usize> = None;
    let mut included_selected = false;
    for index in start..home.len() {
        let flat = &home.flat[index];
        let section = &home.sections[flat.section];
        let mut block = Vec::new();
        if previous_section != Some(flat.section) {
            if !lines.is_empty() {
                block.push(Line::default());
            }
            block.push(heading_line(section));
        }
        block.extend(row_lines(&section.rows[flat.row], width, index == selected));
        let block_len = block.len();
        if used + block_len > height {
            break;
        }
        lines.extend(block);
        used += block_len;
        previous_section = Some(flat.section);
        if index == selected {
            included_selected = true;
        }
    }
    WindowPlan {
        lines,
        included_selected,
    }
}

fn selected_block_lines(home: &DecisionHome, width: usize, selected: usize) -> Vec<Line<'static>> {
    let flat = &home.flat[selected];
    let section = &home.sections[flat.section];
    let mut lines = vec![heading_line(section)];
    lines.extend(row_lines(&section.rows[flat.row], width, true));
    lines
}

fn render_list(
    frame: &mut Frame,
    area: Rect,
    home: &DecisionHome,
    state: &mut DecisionLayoutState,
) {
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    if width == 0 || height == 0 || home.is_empty() {
        return;
    }
    let selected = state.selected.min(home.len() - 1);
    state.selected = selected;
    // A progressive update can move the selected exact owner upward after its
    // section changed. Keep one preceding row/heading in view instead of
    // starting at the selected row and hiding its section context.
    let mut start = if selected < state.offset {
        selected.saturating_sub(1)
    } else {
        state.offset.min(selected)
    };
    let mut plan = build_window(home, width, height, start, selected);
    while !plan.included_selected && start < selected {
        start += 1;
        plan = build_window(home, width, height, start, selected);
    }
    if !plan.included_selected {
        // The selected block alone is taller than the viewport; keep the
        // selected row anchored and let the terminal height bound the lines.
        let lines = selected_block_lines(home, width, selected);
        plan = WindowPlan {
            lines: lines.into_iter().take(height).collect(),
            included_selected: true,
        };
    }
    state.offset = start;
    frame.render_widget(Paragraph::new(plan.lines), area);
}

fn draw_summary(frame: &mut Frame, area: Rect, row: &PresentedRow) {
    let block = components::pane(" Selected task ");
    let inner = block.inner(area);
    let width = usize::from(inner.width);
    let height = usize::from(inner.height);
    if width == 0 || height == 0 {
        frame.render_widget(block, area);
        return;
    }
    let mut lines = summary_lines(row, width);
    lines.truncate(height);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn summary_lines(row: &PresentedRow, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let heading = theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD);
    let muted = theme::muted();
    let primary = theme::foreground(theme::palette().text);
    let action_style = theme::foreground(theme::palette().primary).add_modifier(Modifier::BOLD);
    for part in bounded_wrap(&row.task_display(), width, 2) {
        lines.push(Line::styled(part, heading));
    }
    for part in bounded_wrap(&row.owner_line, width, 2) {
        lines.push(Line::styled(part, muted));
    }
    lines.push(Line::default());
    for part in bounded_wrap(&row.reason, width, 4) {
        lines.push(Line::styled(part, primary));
    }
    for part in theme::wrap_cells(&row.action_label(), width) {
        lines.push(Line::styled(part, action_style));
    }
    push_labeled_lines(&mut lines, "Lifecycle", row.lifecycle.as_deref(), width);
    push_labeled_lines(
        &mut lines,
        "Verification",
        row.verification.as_deref(),
        width,
    );
    push_labeled_lines(&mut lines, "Coverage", row.coverage.as_deref(), width);
    push_labeled_lines(&mut lines, "Recorded", row.recorded_time.as_deref(), width);
    lines.push(Line::from(vec![
        Span::styled("#", components::key()),
        Span::styled("  references", muted),
    ]));
    lines
}

fn push_labeled_lines(
    lines: &mut Vec<Line<'static>>,
    label: &str,
    value: Option<&str>,
    width: usize,
) {
    let Some(value) = value else {
        return;
    };
    let prefix = format!("{label}  ");
    let prefix_width = UnicodeWidthStr::width(prefix.as_str());
    let primary = theme::foreground(theme::palette().text);
    if prefix_width >= width {
        for part in theme::wrap_cells(&format!("{label} {value}"), width) {
            lines.push(Line::styled(part, primary));
        }
        return;
    }
    let value_width = width - prefix_width;
    for (index, part) in theme::wrap_cells(value, value_width)
        .into_iter()
        .enumerate()
    {
        let lead = if index == 0 {
            Span::styled(prefix.clone(), theme::muted())
        } else {
            Span::raw(" ".repeat(prefix_width))
        };
        lines.push(Line::from(vec![lead, Span::styled(part, primary)]));
    }
}

fn bounded_wrap(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    let mut parts = theme::wrap_cells(text, width);
    if parts.len() > max_lines && max_lines > 0 {
        let rest = parts.drain(max_lines - 1..).collect::<Vec<_>>().join(" ");
        parts.push(theme::clip_cells(&rest, width));
    }
    parts
}

fn row_lines(row: &PresentedRow, width: usize, selected: bool) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![Line::default()];
    }
    let selection = components::rich_selection();
    let line_base = if selected {
        selection
    } else {
        Style::default()
    };
    let primary = if selected {
        selection
    } else {
        theme::foreground(theme::palette().text)
    };
    let strong = if selected {
        selection
    } else {
        theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD)
    };
    let muted = if selected { selection } else { theme::muted() };
    let plain = if selected {
        selection
    } else {
        Style::default()
    };
    let action_fg = if selected {
        selection
    } else {
        theme::foreground(theme::palette().primary).add_modifier(Modifier::BOLD)
    };
    let key_fg = if selected {
        selection
    } else {
        components::key()
    };
    let marker = if selected { "› " } else { "  " };
    let content_width = width.saturating_sub(2);
    let task_text = match &row.disambiguator {
        Some(suffix) => {
            let suffix_text = format!(" · {suffix}");
            let suffix_width = UnicodeWidthStr::width(suffix_text.as_str());
            if suffix_width + 4 <= content_width {
                let base = theme::clip_cells(&row.task, content_width - suffix_width);
                format!("{base}{suffix_text}")
            } else {
                theme::clip_cells(&format!("{} · {suffix}", row.task), content_width)
            }
        }
        None => theme::clip_cells(&row.task, content_width),
    };
    let time = row
        .recorded_time
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let time_width = time.map(UnicodeWidthStr::width).unwrap_or(0);
    let task_width = UnicodeWidthStr::width(task_text.as_str());
    let show_time = time.is_some() && task_width + 2 + time_width <= content_width;
    let mut task_spans = vec![
        Span::styled(marker, strong),
        Span::styled(task_text, strong),
    ];
    if show_time {
        let padding = " ".repeat(content_width.saturating_sub(task_width + time_width));
        task_spans.push(Span::styled(padding, plain));
        task_spans.push(Span::styled(
            time.expect("time is present").to_owned(),
            muted,
        ));
    } else {
        let padding = " ".repeat(content_width.saturating_sub(task_width));
        task_spans.push(Span::styled(padding, plain));
    }
    let mut lines = vec![Line::from(task_spans).style(line_base)];

    let inner_width = width.saturating_sub(2);
    let action_label = row.action_label();
    let action_width = UnicodeWidthStr::width(action_label.as_str());
    if inner_width >= action_width + 2 + MIN_REASON_CELLS {
        let reason_budget = inner_width - action_width - 2;
        let mut reason_parts = theme::wrap_cells(&row.reason, reason_budget);
        if reason_parts.len() > 2 {
            let rest = reason_parts.drain(1..).collect::<Vec<_>>().join(" ");
            reason_parts.push(theme::clip_cells(&rest, reason_budget));
        }
        if reason_parts.len() == 1 {
            let first = reason_parts.first().cloned().unwrap_or_default();
            let first_width = UnicodeWidthStr::width(first.as_str());
            let padding = " ".repeat(inner_width.saturating_sub(first_width + action_width));
            let mut spans = vec![
                Span::styled("  ", plain),
                Span::styled(first, primary),
                Span::styled(padding, plain),
            ];
            spans.extend(action_spans(row, key_fg, action_fg));
            lines.push(Line::from(spans).style(line_base));
        } else {
            // Keep a wrapped reason contiguous in reading order; an inline
            // action between its lines would break phrase scanning and make
            // the reason harder to read at 60 columns.
            let mut full_parts = theme::wrap_cells(&row.reason, inner_width);
            if full_parts.len() > 2 {
                let rest = full_parts.drain(1..).collect::<Vec<_>>().join(" ");
                full_parts.push(theme::clip_cells(&rest, inner_width));
            }
            for part in full_parts {
                let part_width = UnicodeWidthStr::width(part.as_str());
                let padding = " ".repeat(inner_width.saturating_sub(part_width));
                lines.push(
                    Line::from(vec![
                        Span::styled("  ", plain),
                        Span::styled(part, primary),
                        Span::styled(padding, plain),
                    ])
                    .style(line_base),
                );
            }
            let mut spans = vec![Span::styled("  ", plain)];
            spans.extend(action_spans(row, key_fg, action_fg));
            let padding = " ".repeat(inner_width.saturating_sub(action_width));
            spans.push(Span::styled(padding, plain));
            lines.push(Line::from(spans).style(line_base));
        }
    } else {
        let mut reason_parts = theme::wrap_cells(&row.reason, inner_width);
        if reason_parts.len() > 2 {
            let rest = reason_parts.drain(1..).collect::<Vec<_>>().join(" ");
            reason_parts.push(theme::clip_cells(&rest, inner_width));
        }
        for part in reason_parts {
            let part_width = UnicodeWidthStr::width(part.as_str());
            let padding = " ".repeat(inner_width.saturating_sub(part_width));
            lines.push(
                Line::from(vec![
                    Span::styled("  ", plain),
                    Span::styled(part, primary),
                    Span::styled(padding, plain),
                ])
                .style(line_base),
            );
        }
        if action_width <= inner_width {
            let mut spans = vec![Span::styled("  ", plain)];
            spans.extend(action_spans(row, key_fg, action_fg));
            let padding = " ".repeat(inner_width.saturating_sub(action_width));
            spans.push(Span::styled(padding, plain));
            lines.push(Line::from(spans).style(line_base));
        } else {
            for part in theme::wrap_cells(&action_label, inner_width) {
                let part_width = UnicodeWidthStr::width(part.as_str());
                let padding = " ".repeat(inner_width.saturating_sub(part_width));
                lines.push(
                    Line::from(vec![
                        Span::styled("  ", plain),
                        Span::styled(part, action_fg),
                        Span::styled(padding, plain),
                    ])
                    .style(line_base),
                );
            }
        }
    }
    lines
}

fn action_spans(row: &PresentedRow, key_style: Style, action_style: Style) -> Vec<Span<'static>> {
    vec![
        Span::styled(row.action_key.clone(), key_style),
        Span::styled(" ", key_style),
        Span::styled(row.action.clone(), action_style),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, CellWidth};
    use ratatui::style::Color;
    use std::process::Command;

    const MONOCHROME_CHILD_ENV: &str = "AGENTURM_DECISION_LAYOUT_MONOCHROME";

    fn owner(name: &str) -> InboxOwnerKey {
        let worker = format!("raw-worker-{name}-canary");
        InboxOwnerKey::new(
            format!("raw-source-{name}-canary"),
            format!("raw-session-{name}-canary"),
            Some(worker.as_str()),
        )
    }

    fn chrome() -> DecisionChrome<'static> {
        DecisionChrome::new("Live")
    }

    fn fixture_home() -> DecisionHome {
        DecisionHome::compose(
            vec![
                DecisionRow::new(owner("wait"), "Invoice rounding")
                    .with_project(Some("/home/private/checkout/billing"))
                    .with_runtime("Codex")
                    .with_worker(Some("Reviewer"))
                    .with_reason("Waiting for approval")
                    .with_action("Approve request")
                    .with_action_key("Enter")
                    .with_lifecycle("Blocked on permission")
                    .with_verification("No check recorded")
                    .with_recorded_time("2026-12-30 09:00:50")
                    .with_coverage("Request history current"),
                DecisionRow::new(owner("input"), "Release notes")
                    .with_project(Some("cli"))
                    .with_runtime("Kiro")
                    .with_reason("Waiting for your input")
                    .with_action("Open request")
                    .with_action_key("Enter")
                    .with_lifecycle("Waiting for input")
                    .with_recorded_time("2026-12-30 09:02:00"),
            ],
            vec![
                DecisionRow::new(owner("work"), "Repair retry handling")
                    .with_project(Some("agenturm"))
                    .with_runtime("Claude Code")
                    .with_reason("Running recorded check")
                    .with_action("Inspect run")
                    .with_action_key("Enter")
                    .with_lifecycle("Agent running")
                    .with_verification("Check in progress")
                    .with_recorded_time("2026-12-30 09:03:00"),
            ],
            vec![
                DecisionRow::new(owner("review"), "Checkout review")
                    .with_project(Some("billing"))
                    .with_runtime("Codex")
                    .with_reason("Edit after last passing test")
                    .with_action("Review changes")
                    .with_action_key("Enter")
                    .with_lifecycle("Completed")
                    .with_verification("Passed before later change")
                    .with_recorded_time("2026-12-30 09:05:00"),
            ],
            vec![
                DecisionRow::new(owner("done"), "Update packaging checks")
                    .with_project(Some("cli"))
                    .with_runtime("Pi")
                    .with_reason("Finished · tests passed")
                    .with_action("Open summary")
                    .with_action_key("Enter")
                    .with_lifecycle("Completed")
                    .with_verification("Passed")
                    .with_recorded_time("2026-12-30 08:50:00"),
            ],
        )
    }

    fn render_text(
        home: &DecisionHome,
        state: &mut DecisionLayoutState,
        chrome: DecisionChrome<'_>,
        width: u16,
        height: u16,
    ) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(frame, home, state, chrome))
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    fn buffer_text(buffer: &Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| {
                let mut x = 0;
                let mut line = String::new();
                while x < buffer.area.width {
                    let symbol = buffer[(x, y)].symbol();
                    line.push_str(symbol);
                    x += symbol.cell_width().max(1);
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn required_frame_sizes_expose_compact_reason_and_wide_summary() {
        let home = fixture_home();
        for (width, height, wide) in [
            (60u16, 18u16, false),
            (80, 24, false),
            (120, 30, true),
            (180, 48, true),
        ] {
            let mut state = DecisionLayoutState::default();
            let text = render_text(&home, &mut state, chrome(), width, height);
            let flat_text = flat(&text);
            assert!(text.contains("Agenturm"), "{width}x{height}: {text}");
            assert!(text.contains("Home"), "{width}x{height}: {text}");
            assert!(flat_text.contains("Live"), "{width}x{height}: {text}");
            assert!(
                flat_text.contains("Needs a response"),
                "{width}x{height}: {text}"
            );
            assert!(flat_text.contains("Working"), "{width}x{height}: {text}");
            assert!(
                flat_text.contains("Ready for review"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("Invoice rounding"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("Waiting for approval"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("Enter Approve request"),
                "{width}x{height}: critical action clipped:\n{text}"
            );
            assert!(text.contains("› "), "{width}x{height}: {text}");
            assert!(
                flat_text.contains("# references"),
                "{width}x{height}: provenance hint missing:\n{text}"
            );
            if wide {
                assert!(text.contains("Selected task"), "{width}x{height}: {text}");
                assert!(flat_text.contains("billing"), "{width}x{height}: {text}");
                assert!(flat_text.contains("Codex"), "{width}x{height}: {text}");
                assert!(flat_text.contains("Lifecycle"), "{width}x{height}: {text}");
                assert!(
                    flat_text.contains("Blocked on permission"),
                    "{width}x{height}: {text}"
                );
                assert!(
                    flat_text.contains("Verification"),
                    "{width}x{height}: {text}"
                );
                assert!(
                    flat_text.contains("No check recorded"),
                    "{width}x{height}: {text}"
                );
                assert!(
                    flat_text.contains("2026-12-30 09:00:50"),
                    "{width}x{height}: {text}"
                );
            } else {
                assert!(
                    !text.contains("Selected task"),
                    "{width}x{height}: compact layout opened an inspector:\n{text}"
                );
                assert!(
                    !flat_text.contains("Lifecycle"),
                    "{width}x{height}: compact layout added technical fields:\n{text}"
                );
            }
            for secret in [
                "raw-source-wait-canary",
                "raw-session-wait-canary",
                "raw-worker-wait-canary",
                "/home/private/checkout/billing",
            ] {
                assert!(
                    !text.contains(secret),
                    "{width}x{height}: leaked {secret}:\n{text}"
                );
            }
        }
    }

    #[test]
    fn empty_sections_are_hidden_and_empty_home_has_no_technical_panel() {
        let working = DecisionRow::new(owner("only"), "Only visible work")
            .with_runtime("Codex")
            .with_reason("Running")
            .with_action("Inspect run");
        let home = DecisionHome::compose(Vec::new(), vec![working], Vec::new(), Vec::new());
        let mut state = DecisionLayoutState::default();
        let text = render_text(&home, &mut state, chrome(), 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("Working"), "{text}");
        assert!(flat_text.contains("Only visible work"), "{text}");
        assert!(!text.contains("Needs a response"), "{text}");
        assert!(!text.contains("Ready for review"), "{text}");
        assert!(!text.contains("Recently finished"), "{text}");

        let empty = DecisionHome::default();
        let mut state = DecisionLayoutState::default();
        let text = render_text(
            &empty,
            &mut state,
            DecisionChrome {
                source: "Live",
                message: Some("Saved view"),
                empty: Some("Nothing needs you right now"),
                ..Default::default()
            },
            120,
            30,
        );
        let flat_text = flat(&text);
        assert!(flat_text.contains("Nothing needs you right now"), "{text}");
        assert!(!text.contains("Selected task"), "{text}");
        assert!(!text.contains("Evidence"), "{text}");
        assert!(!text.contains("Needs a response"), "{text}");
        assert!(!text.contains("Working"), "{text}");
    }

    #[test]
    fn duplicate_titles_use_safe_disambiguation_at_eighty_columns() {
        let rows = vec![
            DecisionRow::new(owner("a"), "Checkout review")
                .with_project(Some("billing"))
                .with_runtime("Codex")
                .with_reason("Edit reported")
                .with_action("Review changes"),
            DecisionRow::new(owner("b"), "Checkout review")
                .with_project(Some("web"))
                .with_runtime("Claude Code")
                .with_reason("Edit reported")
                .with_action("Review changes"),
            DecisionRow::new(owner("c"), "Checkout review")
                .with_project(Some("web"))
                .with_runtime("Claude Code")
                .with_reason("Edit reported")
                .with_action("Review changes"),
            DecisionRow::new(owner("d"), "Checkout review")
                .with_project(Some("/private/team/checkout-web/"))
                .with_runtime("Codex")
                .with_reason("Edit reported")
                .with_action("Review changes"),
        ];
        let home = DecisionHome::compose(Vec::new(), Vec::new(), rows, Vec::new());
        let mut state = DecisionLayoutState::default();
        let text = render_text(&home, &mut state, chrome(), 80, 24);
        let flat_text = flat(&text);
        assert_eq!(
            flat_text.matches("Checkout review").count(),
            4,
            "same-title rows must all render:\n{text}"
        );
        assert!(flat_text.contains("billing · Codex"), "{text}");
        assert!(flat_text.contains("web · Claude Code"), "{text}");
        assert!(flat_text.contains("1 of 2"), "{text}");
        assert!(flat_text.contains("2 of 2"), "{text}");
        assert!(flat_text.contains("checkout-web"), "{text}");
        assert!(!text.contains("/private/team/checkout-web/"), "{text}");
        for secret in [
            "raw-source-a-canary",
            "raw-session-a-canary",
            "raw-worker-a-canary",
        ] {
            assert!(!text.contains(secret), "leaked {secret}:\n{text}");
        }
    }

    #[test]
    fn unsafe_tokens_are_sanitized_and_key_values_are_redacted() {
        let key = owner("secret");
        let home = DecisionHome::compose(
            vec![
                DecisionRow::new(key.clone(), "raw-session-secret-canary")
                    .with_project(Some("/home/private/canary-secret/project-tail"))
                    .with_runtime("harness.codex-raw-canary")
                    .with_worker(Some("raw-worker-secret-canary"))
                    .with_reason("Awaiting reply from raw-session-secret-canary")
                    .with_action("Approve\nrequest\u{1b}[31m")
                    .with_lifecycle("Blocked")
                    .with_recorded_time("2026-12-30 09:00:50"),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let info = home.row(0).expect("row exists");
        assert_eq!(info.task, "project-tail · 2026-12-30 09:00:50");
        assert_eq!(info.context, "project-tail · Unknown runtime");
        assert!(!info.task.contains("Untitled task"));
        assert_eq!(info.reason, "Awaiting reply from …");
        assert!(!info.action.contains('\u{1b}'));
        let mut state = DecisionLayoutState::default();
        for (width, height) in [(60, 18), (120, 30)] {
            let text = render_text(&home, &mut state, chrome(), width, height);
            for secret in [
                "raw-source-secret-canary",
                "raw-session-secret-canary",
                "raw-worker-secret-canary",
                "/home/private/canary-secret/project-tail",
                "harness.codex-raw-canary",
            ] {
                assert!(
                    !text.contains(secret),
                    "{width}x{height}: leaked {secret}:\n{text}"
                );
            }
            assert!(!text.contains('\u{1b}'), "{width}x{height}: raw control");
        }
    }

    #[test]
    fn provider_is_not_repeated_across_rows() {
        let rows = (0..4)
            .map(|index| {
                DecisionRow::new(owner(&format!("p{index}")), format!("Task {index}"))
                    .with_project(Some("checkout"))
                    .with_runtime("Codex")
                    .with_reason(format!("Reason {index}"))
                    .with_action("Open")
            })
            .collect::<Vec<_>>();
        let home = DecisionHome::compose(Vec::new(), rows, Vec::new(), Vec::new());
        let mut state = DecisionLayoutState::default();
        let compact = render_text(&home, &mut state, chrome(), 80, 24);
        assert_eq!(
            compact.matches("Codex").count(),
            0,
            "compact rows repeated provider:\n{compact}"
        );
        let mut state = DecisionLayoutState::default();
        let wide = render_text(&home, &mut state, chrome(), 120, 30);
        assert_eq!(
            wide.matches("Codex").count(),
            1,
            "summary repeated provider:\n{wide}"
        );
    }

    #[test]
    fn every_session_is_reachable_at_minimum_size() {
        let mut needs = Vec::new();
        let mut working = Vec::new();
        let mut ready = Vec::new();
        let mut finished = Vec::new();
        for index in 0..12usize {
            let row = DecisionRow::new(owner(&format!("reach-{index}")), format!("Task {index}"))
                .with_runtime("Codex")
                .with_reason(format!("Reason {index}"))
                .with_action(format!("Open detail {index}"));
            match index % 4 {
                0 => needs.push(row),
                1 => working.push(row),
                2 => ready.push(row),
                _ => finished.push(row),
            }
        }
        let home = DecisionHome::compose(needs, working, ready, finished);
        assert_eq!(home.len(), 12);
        let keys = (0..home.len())
            .map(|index| home.key_at(index).expect("row has key").clone())
            .collect::<Vec<_>>();
        assert_eq!(
            keys.iter().collect::<BTreeSet<_>>().len(),
            12,
            "exact owner keys must stay distinct"
        );
        let mut state = DecisionLayoutState::default();
        for index in 0..home.len() {
            let info = home.row(index).expect("row exists");
            let title = info.task.to_owned();
            let action = format!("{} {}", info.action_key, info.action);
            state.selected = index;
            let text = render_text(&home, &mut state, chrome(), 60, 18);
            let flat_text = flat(&text);
            assert!(
                flat_text.contains(&title),
                "row {index} ({title}) not reachable:\n{text}"
            );
            assert!(
                flat_text.contains(&action),
                "action {index} ({action}) not reachable:\n{text}"
            );
            assert_eq!(
                text.matches('›').count(),
                1,
                "row {index} should have one marker:\n{text}"
            );
            assert!(state.offset <= index);
        }
        assert!(
            state.offset > 0,
            "scrolling should advance for the last row"
        );
        assert!(state.select_key(&home, &keys[11]));
        assert_eq!(state.selected, 11);
        let mut back = DecisionLayoutState {
            selected: 0,
            offset: state.offset,
        };
        let _ = render_text(&home, &mut back, chrome(), 60, 18);
        assert_eq!(back.offset, 0);
    }

    #[test]
    fn long_critical_actions_wrap_instead_of_clipping() {
        let home = DecisionHome::compose(
            vec![
                DecisionRow::new(owner("long"), "Review the billing change")
                    .with_runtime("Codex")
                    .with_reason("Waiting for approval")
                    .with_action("Approve cargo test -p billing after review")
                    .with_action_key("Enter"),
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let mut state = DecisionLayoutState::default();
        let text = render_text(&home, &mut state, chrome(), 60, 18);
        let flat_text = flat(&text);
        assert!(
            flat_text.contains("Approve cargo test -p billing after review"),
            "critical action clipped:\n{text}"
        );
    }

    #[test]
    fn unicode_labels_and_graphemes_render_whole() {
        let home = DecisionHome::compose(
            Vec::new(),
            Vec::new(),
            vec![
                DecisionRow::new(owner("u1"), "修复重试 · Cafe\u{301} 👩‍💻")
                    .with_project(Some("支払い"))
                    .with_runtime("Claude Code")
                    .with_reason("承認待ち · 修正を確認")
                    .with_action("確認を開く")
                    .with_recorded_time("2026-12-30 09:00:50"),
                DecisionRow::new(owner("u2"), "修复重试 · Cafe\u{301} 👩‍💻")
                    .with_project(Some("領収書"))
                    .with_runtime("Kiro")
                    .with_reason("入力待ち")
                    .with_action("リクエストを開く")
                    .with_recorded_time("2026-12-30 09:01:00"),
            ],
            Vec::new(),
        );
        for (width, height) in [(60u16, 18u16), (120, 30)] {
            let mut state = DecisionLayoutState::default();
            let text = render_text(&home, &mut state, chrome(), width, height);
            let flat_text = flat(&text);
            assert!(text.contains("修复重试"), "{width}x{height}: {text}");
            assert!(text.contains("Cafe\u{301}"), "{width}x{height}: {text}");
            assert!(text.contains("👩‍💻"), "{width}x{height}: {text}");
            assert!(
                flat_text.contains("承認待ち · 修正を確認"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("Enter 確認を開く"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("修复重试 · Cafe\u{301} 👩‍💻 · 支払い · Claude Code"),
                "{width}x{height}: {text}"
            );
            assert!(
                flat_text.contains("修复重试 · Cafe\u{301} 👩‍💻 · 領収書 · Kiro"),
                "{width}x{height}: {text}"
            );
            if width >= 120 {
                assert!(text.contains("Selected task"), "{width}x{height}: {text}");
                assert!(flat_text.contains("支払い"), "{width}x{height}: {text}");
            } else {
                assert!(!text.contains("Selected task"), "{width}x{height}: {text}");
            }
        }
    }

    #[test]
    fn resize_notice_and_notice_line_avoid_extra_panels() {
        let home = fixture_home();
        let mut state = DecisionLayoutState::default();
        for (width, height) in [(59, 18), (60, 17)] {
            let text = render_text(&home, &mut state, chrome(), width, height);
            assert!(
                text.contains("Terminal too small") && text.contains("60×18"),
                "{width}x{height}: {text}"
            );
        }
        let text = render_text(
            &home,
            &mut state,
            DecisionChrome {
                source: "Live",
                notice: Some("Request history incomplete"),
                ..Default::default()
            },
            120,
            30,
        );
        assert!(flat(&text).contains("Request history incomplete"), "{text}");
        assert!(text.contains("Selected task"), "{text}");
    }

    #[test]
    fn monochrome_child_renders_without_colors() {
        let Ok(mode) = std::env::var(MONOCHROME_CHILD_ENV) else {
            return;
        };
        assert_eq!(mode, "1");
        let _appearance = crate::theme::Picker::new();
        assert!(!crate::colors(), "monochrome child unexpectedly has colors");
        let home = fixture_home();
        for (width, height) in [(60u16, 18u16), (120, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut state = DecisionLayoutState::default();
            terminal
                .draw(|frame| draw(frame, &home, &mut state, chrome()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert!(
                buffer
                    .content()
                    .iter()
                    .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset),
                "{width}x{height}: monochrome paint included a color"
            );
            let text = buffer_text(buffer);
            let flat_text = flat(&text);
            for needle in [
                "Needs a response",
                "Working",
                "Ready for review",
                "Invoice rounding",
                "Waiting for approval",
                "Enter Approve request",
                "# references",
            ] {
                assert!(
                    flat_text.contains(needle),
                    "{width}x{height}: lost {needle:?}:\n{text}"
                );
            }
            assert!(text.contains("› "), "{width}x{height}: {text}");
            if width >= 120 {
                assert!(text.contains("Selected task"), "{width}x{height}: {text}");
            }
        }
    }

    #[test]
    fn anonymous_rows_keep_exact_keys_and_time_derived_labels_without_untitled() {
        let rows = (0..24)
            .map(|index| {
                let key = InboxOwnerKey::new(
                    format!("raw-source-anon-{index}"),
                    format!("raw-session-anon-{index}"),
                    None,
                );
                DecisionRow::new(key, "bce737f5-19c9-4eb8-88b2-364d2bb58c31")
                    .with_project(Some("payments-api"))
                    .with_runtime("Pi")
                    .with_reason("Run completed")
                    .with_action("Review run")
                    .with_recorded_time(format!("2026-12-30 09:00:{index:02}"))
            })
            .collect::<Vec<_>>();
        let home = DecisionHome::compose(Vec::new(), Vec::new(), Vec::new(), rows);
        assert_eq!(home.len(), 24);
        let mut keys = BTreeSet::new();
        for index in 0..24 {
            let row = home.row(index).expect("row");
            assert_eq!(
                row.task,
                format!("payments-api · Pi · 2026-12-30 09:00:{index:02}")
            );
            assert!(!row.task.contains("Untitled task"), "{}", row.task);
            keys.insert(row.key.clone());
            let mut state = DecisionLayoutState::default();
            assert!(state.select_key(&home, row.key));
        }
        assert_eq!(keys.len(), 24, "each anonymous run stays selectable by key");
        let mut state = DecisionLayoutState::default();
        let text = render_text(&home, &mut state, chrome(), 120, 30);
        assert!(!text.contains("Untitled task"), "{text}");
    }

    #[test]
    fn monochrome_monochrome_mode_keeps_sections_and_focus() {
        if std::env::var_os(MONOCHROME_CHILD_ENV).is_some() {
            return;
        }
        let exe = std::env::current_exe().expect("current test binary");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "agenturm-decision-layout-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("agenturm-rust")).unwrap();
        let output = Command::new(exe)
            .arg("workspace::command_center::decision_layout::tests::monochrome_child_renders_without_colors")
            .arg("--exact")
            .arg("--nocapture")
            .env(MONOCHROME_CHILD_ENV, "1")
            .env("NO_COLOR", "1")
            .env("AGENTURM_UI_PREFERENCES", "1")
            .env("XDG_CONFIG_HOME", &root)
            .output()
            .expect("run monochrome child");
        let _ = std::fs::remove_dir_all(&root);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "monochrome child failed:\n{stdout}\n{stderr}"
        );
    }
}
