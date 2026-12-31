//! "While away" changes summary, drill-down and Mark reviewed / Undo state.
//!
//! This module is the typed UI half of the visit flow. The application layer
//! owns durable cursors and acknowledgements through the A6 bookmarks and A7
//! delta contracts, then projects the result into [`VisitState`]. The renderer
//! only draws safe display labels supplied by the application: exact kernel
//! identities travel inside state/action requests for validation and are never
//! printed in ordinary rows. Opening or drawing this view never acknowledges
//! anything and never advances a cursor.
//!
//! Key map (the shell forwards plain keys when no text input is active):
//! - compact summary: `Enter` opens drill-down, `M` asks to mark the displayed
//!   scope reviewed (or start tracking on a first visit), `U` undoes the latest
//!   review, `Esc` exits to the shell;
//! - drill-down: `Esc` returns to the compact summary, arrows/`j`/`k`/Home/End
//!   move, `Enter` folds a group, `m` marks the selected group or entry, `M`
//!   marks all displayed changes, `U` undoes the latest review.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::decision_delta::{
    DecisionChangeGroup, DecisionCursor, DecisionCursorIdentity, DecisionDeltaCoverage,
    DecisionDeltaReason, DecisionDeltaStatus,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::evidence_inbox::human_time;
use crate::{components, heading_style, theme};

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 18;

/// Closed reason the review state cannot be written or trusted. Messages are
/// plain-language and never contain paths, raw identifiers or payload text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitStateIssue {
    ReadOnlyMode,
    FilePermissions,
    CorruptState,
    HistoryChanged,
    PermissionDenied,
    Unavailable,
}

impl VisitStateIssue {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnlyMode => "read-only mode",
            Self::FilePermissions => "review files are read-only",
            Self::CorruptState => "saved review state is damaged",
            Self::HistoryChanged => "history changed since the saved review state",
            Self::PermissionDenied => "review state permission denied",
            Self::Unavailable => "review state unavailable",
        }
    }

    pub fn sentence(self) -> &'static str {
        match self {
            Self::ReadOnlyMode => {
                "Read-only mode · changes are shown but cannot be marked reviewed."
            }
            Self::FilePermissions => {
                "Review state is read-only · changes are shown but cannot be marked reviewed."
            }
            Self::CorruptState => {
                "Saved review state could not be read · nothing was marked reviewed."
            }
            Self::HistoryChanged => {
                "History changed since the saved review state · earlier acknowledgements were not applied."
            }
            Self::PermissionDenied => {
                "Review state permission denied · changes are shown without acknowledgment."
            }
            Self::Unavailable => {
                "Review state is unavailable · changes are shown without acknowledgment."
            }
        }
    }
}

/// Availability of the review-state half of the summary. Delta status remains
/// in [`DecisionDeltaCoverage`] so a first visit and cursor invalidation are
/// never collapsed into an all-clear.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitAvailability {
    Ready,
    Loading,
    ReadOnly { reason: VisitStateIssue },
    Damaged { reason: VisitStateIssue },
}

impl VisitAvailability {
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Loading => "Loading",
            Self::ReadOnly { reason } => reason.label(),
            Self::Damaged { reason } => reason.label(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VisitCounts {
    pub new_waits: usize,
    pub finishes: usize,
    pub recoveries: usize,
    pub verification_gaps: usize,
}

impl VisitCounts {
    pub fn total(self) -> usize {
        self.new_waits + self.finishes + self.recoveries + self.verification_gaps
    }

    pub fn group_count(self, group: DecisionChangeGroup) -> usize {
        match group {
            DecisionChangeGroup::NewWaits => self.new_waits,
            DecisionChangeGroup::Finishes => self.finishes,
            DecisionChangeGroup::Recoveries => self.recoveries,
            DecisionChangeGroup::VerificationGaps => self.verification_gaps,
        }
    }
}

/// Safe display labels for one exact owner/entry. The application supplies
/// them; the UI never reads raw history or invents an owner association.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VisitSubject {
    pub task: String,
    pub owner: String,
    pub reason: String,
    pub note: Option<String>,
}

/// One retained change identity paired with safe display labels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitEntry {
    pub group: DecisionChangeGroup,
    pub identity: DecisionCursorIdentity,
    pub revision: u64,
    pub stable_sequence: u64,
    pub observed_at_unix_ns: Option<u64>,
    pub subject: VisitSubject,
    pub reviewed: bool,
}

/// One bounded A7 change group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitGroupView {
    pub group: DecisionChangeGroup,
    pub count: usize,
    pub entries: Vec<VisitEntry>,
    pub truncated: bool,
}

impl VisitGroupView {
    pub fn retained_count(&self) -> usize {
        self.entries.len()
    }

    pub fn reviewed_retained(&self) -> usize {
        self.entries.iter().filter(|entry| entry.reviewed).count()
    }
}

/// Exact identity/revision one displayed acknowledgement names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitScopedEntry {
    pub group: DecisionChangeGroup,
    pub identity: DecisionCursorIdentity,
    pub revision: u64,
}

/// Opaque displayed scope of one rendered summary. A later deliberate
/// acknowledgement carries this exact scope; the application rejects it when
/// the history/incarnation/baseline no longer matches. It is never rendered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitDisplayedScope {
    pub history_identity: String,
    pub snapshot_id: ReadSnapshot,
    pub baseline: Option<DecisionCursor>,
    pub entries: Vec<VisitScopedEntry>,
    pub next_cursor: Option<DecisionCursor>,
    pub coverage_complete: bool,
    pub counts: VisitCounts,
    pub entries_truncated: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitReviewedScope {
    DisplayedChanges,
    Group(DecisionChangeGroup),
    Entry(DecisionChangeGroup),
}

impl VisitReviewedScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::DisplayedChanges => "Displayed changes",
            Self::Group(DecisionChangeGroup::NewWaits) => "Waiting changes",
            Self::Group(DecisionChangeGroup::Finishes) => "Finished changes",
            Self::Group(DecisionChangeGroup::Recoveries) => "Recovered changes",
            Self::Group(DecisionChangeGroup::VerificationGaps) => "Verification gaps",
            Self::Entry(DecisionChangeGroup::NewWaits) => "Waiting entry",
            Self::Entry(DecisionChangeGroup::Finishes) => "Finished entry",
            Self::Entry(DecisionChangeGroup::Recoveries) => "Recovered entry",
            Self::Entry(DecisionChangeGroup::VerificationGaps) => "Verification entry",
        }
    }
}

/// One reviewed-history entry. `can_undo` is true only for the latest active
/// acknowledgement when the state is writable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitReviewedRecord {
    pub id: u64,
    pub acknowledged_at_unix_ns: Option<u64>,
    pub scope: VisitReviewedScope,
    pub counts: VisitCounts,
    pub entry_count: usize,
    pub undone: bool,
    pub can_undo: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VisitView {
    #[default]
    Compact,
    Detail,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)] // Exact identity stays inline for transient key requests.
pub enum VisitAckScope {
    DisplayedChanges,
    Group(DecisionChangeGroup),
    Entry {
        group: DecisionChangeGroup,
        identity: DecisionCursorIdentity,
        revision: u64,
    },
}

/// Deliberate acknowledgement request produced only by an explicit key press.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitActionRequest {
    pub scope: VisitAckScope,
    pub displayed: VisitDisplayedScope,
}

/// Deliberate undo request for the latest active reviewed record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitUndoRequest {
    pub record_id: u64,
    pub history_identity: String,
    pub expected_baseline: Option<DecisionCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VisitEvent {
    None,
    Exit,
    OpenDetail,
    Back,
    Acknowledge(Box<VisitActionRequest>),
    Undo(Box<VisitUndoRequest>),
}

/// Typed UI state for the While away summary, drill-down and reviewed history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VisitState {
    pub availability: VisitAvailability,
    pub coverage: DecisionDeltaCoverage,
    pub counts: VisitCounts,
    pub groups: BTreeMap<DecisionChangeGroup, VisitGroupView>,
    pub reviewed_history: Vec<VisitReviewedRecord>,
    pub displayed: VisitDisplayedScope,
    pub view: VisitView,
    pub selected: usize,
    pub collapsed: BTreeSet<DecisionChangeGroup>,
    pub notice: Option<String>,
    pub detail_scroll: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum DetailRow {
    GroupHeader(DecisionChangeGroup),
    Entry(DecisionChangeGroup, usize),
    ReviewedHeader,
    Reviewed(usize),
}

pub fn group_label(group: DecisionChangeGroup) -> &'static str {
    match group {
        DecisionChangeGroup::NewWaits => "Waiting",
        DecisionChangeGroup::Finishes => "Finished",
        DecisionChangeGroup::Recoveries => "Recovered",
        DecisionChangeGroup::VerificationGaps => "Needs verification",
    }
}

pub fn group_heading(group: DecisionChangeGroup) -> &'static str {
    match group {
        DecisionChangeGroup::NewWaits => "New waits",
        DecisionChangeGroup::Finishes => "Finished",
        DecisionChangeGroup::Recoveries => "Recoveries",
        DecisionChangeGroup::VerificationGaps => "Verification gaps",
    }
}

/// Compact plain-language counts for non-zero groups. Empty groups stay out of
/// the compact line so an all-zero state reads as no changes rather than four
/// noisy zeros.
pub fn counts_summary(counts: VisitCounts) -> String {
    let mut parts = Vec::new();
    if counts.new_waits > 0 {
        parts.push(format!("{} waiting", counts.new_waits));
    }
    if counts.finishes > 0 {
        parts.push(format!("{} finished", counts.finishes));
    }
    if counts.recoveries > 0 {
        parts.push(format!("{} recovered", counts.recoveries));
    }
    if counts.verification_gaps > 0 {
        parts.push(format!("{} needs verification", counts.verification_gaps));
    }
    parts.join(" · ")
}

impl VisitState {
    pub fn new(
        availability: VisitAvailability,
        coverage: DecisionDeltaCoverage,
        counts: VisitCounts,
        groups: BTreeMap<DecisionChangeGroup, VisitGroupView>,
        reviewed_history: Vec<VisitReviewedRecord>,
        displayed: VisitDisplayedScope,
    ) -> Self {
        let mut state = Self {
            availability,
            coverage,
            counts,
            groups,
            reviewed_history,
            displayed,
            view: VisitView::Compact,
            selected: 0,
            collapsed: BTreeSet::new(),
            notice: None,
            detail_scroll: 0,
        };
        state.clamp_selection();
        state
    }

    pub fn set_notice(&mut self, notice: impl Into<String>) {
        self.notice = Some(notice.into());
    }

    pub fn is_partial(&self) -> bool {
        self.coverage.page_truncated
            || self.coverage.collection_truncated
            || self.coverage.history_partial
            || self.coverage.entries_truncated
            || self.coverage.cursor_revisions_truncated
            || self.coverage.ignored_revisions > 0
    }

    pub fn partial_note(&self) -> Option<&'static str> {
        if self.coverage.page_truncated || self.coverage.collection_truncated {
            Some("Partial history · some changes may be missing.")
        } else if self.coverage.entries_truncated || self.coverage.cursor_revisions_truncated {
            Some("Change list is bounded · more changes exist than shown.")
        } else if self.coverage.history_partial {
            Some("Partial history · older retained history was not available.")
        } else if self.coverage.ignored_revisions > 0 {
            Some("Some invalid revisions were ignored.")
        } else {
            None
        }
    }

    pub fn can_undo(&self) -> bool {
        self.latest_undo_id().is_some()
    }

    pub fn latest_undo_id(&self) -> Option<u64> {
        if !self.availability.is_ready() {
            return None;
        }
        self.reviewed_history
            .iter()
            .filter(|record| record.can_undo && !record.undone)
            .map(|record| record.id)
            .max()
    }

    /// True when the compact "mark displayed reviewed" action is both
    /// available and meaningful for the current displayed scope.
    pub fn can_acknowledge_displayed(&self) -> bool {
        if !self.availability.is_ready()
            || matches!(
                self.coverage.status,
                DecisionDeltaStatus::InvalidCurrentView
            )
            || !self.displayed.coverage_complete
            || self.displayed.entries_truncated
            || self.displayed.next_cursor.is_none()
        {
            return false;
        }
        self.counts.total() > 0 || self.coverage.status != DecisionDeltaStatus::Continuing
    }

    pub fn mark_displayed_label(&self) -> &'static str {
        if self.coverage.status == DecisionDeltaStatus::Continuing && self.counts.total() > 0 {
            "Mark reviewed"
        } else {
            "Start tracking"
        }
    }

    pub fn status_label(&self) -> &'static str {
        match self.availability {
            VisitAvailability::Loading => "Loading",
            VisitAvailability::Damaged { .. } => "Review state unavailable",
            VisitAvailability::ReadOnly { .. } => "Read-only",
            VisitAvailability::Ready => match self.coverage.status {
                DecisionDeltaStatus::FirstVisit => "First visit",
                DecisionDeltaStatus::Continuing => "While away",
                DecisionDeltaStatus::CursorExpired
                | DecisionDeltaStatus::CursorInvalid
                | DecisionDeltaStatus::CursorInvalidated => "Baseline unavailable",
                DecisionDeltaStatus::InvalidCurrentView => "Unavailable",
            },
        }
    }

    pub fn header_status(&self) -> String {
        match self.availability {
            VisitAvailability::Ready => match self.coverage.status {
                DecisionDeltaStatus::FirstVisit => "First visit".into(),
                DecisionDeltaStatus::Continuing => {
                    if self.is_partial() {
                        format!("{} · partial", counts_or_empty(self.counts))
                    } else if self.counts.total() == 0 {
                        "No changes".into()
                    } else {
                        format!("{} changes", self.counts.total())
                    }
                }
                DecisionDeltaStatus::CursorExpired => "Baseline expired".into(),
                DecisionDeltaStatus::CursorInvalid => "Baseline invalid".into(),
                DecisionDeltaStatus::CursorInvalidated => "Baseline reset".into(),
                DecisionDeltaStatus::InvalidCurrentView => "History unavailable".into(),
            },
            VisitAvailability::Loading => "Loading".into(),
            VisitAvailability::ReadOnly { reason } => format!("Read-only · {}", reason.label()),
            VisitAvailability::Damaged { reason } => format!("Unavailable · {}", reason.label()),
        }
    }

    fn has_details(&self) -> bool {
        !self.detail_rows().is_empty()
    }

    fn detail_rows(&self) -> Vec<DetailRow> {
        let mut rows = Vec::new();
        for group in [
            DecisionChangeGroup::NewWaits,
            DecisionChangeGroup::Finishes,
            DecisionChangeGroup::Recoveries,
            DecisionChangeGroup::VerificationGaps,
        ] {
            let Some(view) = self.groups.get(&group) else {
                continue;
            };
            if view.count == 0 && view.entries.is_empty() {
                continue;
            }
            rows.push(DetailRow::GroupHeader(group));
            if !self.collapsed.contains(&group) {
                for index in 0..view.entries.len() {
                    rows.push(DetailRow::Entry(group, index));
                }
            }
        }
        if !self.reviewed_history.is_empty() {
            rows.push(DetailRow::ReviewedHeader);
            for index in 0..self.reviewed_history.len() {
                rows.push(DetailRow::Reviewed(index));
            }
        }
        rows
    }

    fn clamp_selection(&mut self) {
        let len = self.detail_rows().len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    fn move_selection(&mut self, forward: bool) {
        let len = self.detail_rows().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = if forward {
            (self.selected + 1).min(len - 1)
        } else {
            self.selected.saturating_sub(1)
        };
    }

    fn selected_row(&self) -> Option<DetailRow> {
        let rows = self.detail_rows();
        rows.get(self.selected).cloned()
    }

    fn acknowledge_event(&self, scope: VisitAckScope) -> VisitEvent {
        if !self.availability.is_ready() {
            return VisitEvent::None;
        }
        if matches!(scope, VisitAckScope::DisplayedChanges) && !self.can_acknowledge_displayed() {
            return VisitEvent::None;
        }
        VisitEvent::Acknowledge(Box::new(VisitActionRequest {
            scope,
            displayed: self.displayed.clone(),
        }))
    }

    fn undo_event(&self) -> VisitEvent {
        let Some(record_id) = self.latest_undo_id() else {
            return VisitEvent::None;
        };
        VisitEvent::Undo(Box::new(VisitUndoRequest {
            record_id,
            history_identity: self.displayed.history_identity.clone(),
            expected_baseline: self.displayed.baseline.clone(),
        }))
    }

    pub fn handle_key(&mut self, key: KeyCode) -> VisitEvent {
        match self.view {
            VisitView::Compact => match key {
                KeyCode::Esc => VisitEvent::Exit,
                KeyCode::Enter => {
                    if self.has_details() {
                        self.view = VisitView::Detail;
                        self.collapsed.clear();
                        self.selected = 0;
                        self.detail_scroll = 0;
                        VisitEvent::OpenDetail
                    } else {
                        VisitEvent::None
                    }
                }
                KeyCode::Char('m') | KeyCode::Char('M') => {
                    self.acknowledge_event(VisitAckScope::DisplayedChanges)
                }
                KeyCode::Char('u') | KeyCode::Char('U') => self.undo_event(),
                _ => VisitEvent::None,
            },
            VisitView::Detail => match key {
                KeyCode::Esc => {
                    self.view = VisitView::Compact;
                    VisitEvent::Back
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_selection(false);
                    VisitEvent::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_selection(true);
                    VisitEvent::None
                }
                KeyCode::Home => {
                    self.selected = 0;
                    VisitEvent::None
                }
                KeyCode::End => {
                    let len = self.detail_rows().len();
                    self.selected = len.saturating_sub(1);
                    VisitEvent::None
                }
                KeyCode::Enter => {
                    if let Some(DetailRow::GroupHeader(group)) = self.selected_row() {
                        if !self.collapsed.remove(&group) {
                            self.collapsed.insert(group);
                        }
                        self.clamp_selection();
                    }
                    VisitEvent::None
                }
                KeyCode::Char('m') => match self.selected_row() {
                    Some(DetailRow::GroupHeader(group)) => {
                        self.acknowledge_event(VisitAckScope::Group(group))
                    }
                    Some(DetailRow::Entry(group, index)) => {
                        let Some(view) = self.groups.get(&group) else {
                            return VisitEvent::None;
                        };
                        let Some(entry) = view.entries.get(index) else {
                            return VisitEvent::None;
                        };
                        self.acknowledge_event(VisitAckScope::Entry {
                            group,
                            identity: entry.identity.clone(),
                            revision: entry.revision,
                        })
                    }
                    _ => VisitEvent::None,
                },
                KeyCode::Char('M') => self.acknowledge_event(VisitAckScope::DisplayedChanges),
                KeyCode::Char('u') | KeyCode::Char('U') => self.undo_event(),
                _ => VisitEvent::None,
            },
        }
    }
}

fn counts_or_empty(counts: VisitCounts) -> String {
    let summary = counts_summary(counts);
    if summary.is_empty() {
        "No changes".into()
    } else {
        summary
    }
}

fn push_wrapped(lines: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style) {
    for line in theme::wrap_cells(text, width) {
        lines.push(Line::styled(line, style));
    }
}

fn status_lines(state: &VisitState, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::styled(
        theme::clip_cells(state.status_label(), width),
        heading_style(),
    )];
    match state.availability {
        VisitAvailability::Loading => {
            push_wrapped(
                &mut lines,
                "Loading saved review state…",
                width,
                theme::muted(),
            );
        }
        VisitAvailability::Damaged { reason } => {
            push_wrapped(&mut lines, reason.sentence(), width, theme::muted());
        }
        VisitAvailability::ReadOnly { reason } => {
            push_wrapped(&mut lines, reason.sentence(), width, theme::muted());
            if state.counts.total() > 0 {
                push_wrapped(
                    &mut lines,
                    &format!("{} changed since your last review.", state.counts.total()),
                    width,
                    Style::default(),
                );
                push_wrapped(
                    &mut lines,
                    &counts_summary(state.counts),
                    width,
                    theme::muted(),
                );
            }
        }
        VisitAvailability::Ready => match state.coverage.status {
            DecisionDeltaStatus::FirstVisit => {
                push_wrapped(
                    &mut lines,
                    "No earlier review baseline · no backlog was created.",
                    width,
                    theme::muted(),
                );
                if state.can_acknowledge_displayed() {
                    push_wrapped(
                        &mut lines,
                        "Start tracking to see changes that arrive after this visit.",
                        width,
                        Style::default(),
                    );
                }
            }
            DecisionDeltaStatus::Continuing => {
                if state.counts.total() == 0 {
                    push_wrapped(
                        &mut lines,
                        "No changes since your last review.",
                        width,
                        theme::muted(),
                    );
                } else {
                    push_wrapped(
                        &mut lines,
                        &counts_summary(state.counts),
                        width,
                        Style::default(),
                    );
                }
            }
            DecisionDeltaStatus::CursorExpired
            | DecisionDeltaStatus::CursorInvalid
            | DecisionDeltaStatus::CursorInvalidated => {
                push_wrapped(
                    &mut lines,
                    "Earlier changes cannot be compared to this history. No backlog was fabricated.",
                    width,
                    theme::muted(),
                );
                if state.can_acknowledge_displayed() {
                    push_wrapped(
                        &mut lines,
                        "Start tracking from the currently displayed history.",
                        width,
                        Style::default(),
                    );
                }
            }
            DecisionDeltaStatus::InvalidCurrentView => {
                push_wrapped(
                    &mut lines,
                    "History identity is unavailable · changes since last visit cannot be shown.",
                    width,
                    theme::muted(),
                );
            }
        },
    }
    if let Some(note) = state.partial_note() {
        push_wrapped(&mut lines, note, width, theme::muted());
    }
    if let Some(notice) = state.notice.as_deref() {
        push_wrapped(&mut lines, notice, width, theme::muted());
    }
    if state.coverage.status != DecisionDeltaStatus::Continuing
        && state
            .coverage
            .has_reason(DecisionDeltaReason::CursorExpired)
    {
        push_wrapped(&mut lines, "Saved cursor expired.", width, theme::muted());
    }
    lines
}

/// Compact summary lines suitable for compositing into Home. This is pure: it
/// never advances a cursor or changes review state.
pub fn compact_lines(state: &VisitState, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    match state.availability {
        VisitAvailability::Loading => {
            lines.push(Line::styled("Loading changes", heading_style()));
        }
        VisitAvailability::Damaged { reason } => {
            lines.push(Line::styled("Review state unavailable", heading_style()));
            push_wrapped(&mut lines, reason.sentence(), width, theme::muted());
        }
        VisitAvailability::ReadOnly { .. } => {
            let heading = if state.coverage.status == DecisionDeltaStatus::FirstVisit {
                "First visit".to_owned()
            } else if state.counts.total() == 0 {
                "No changes while away".to_owned()
            } else {
                format!("{} changes while away", state.counts.total())
            };
            lines.push(Line::styled(
                theme::clip_cells(&heading, width),
                heading_style(),
            ));
            if state.counts.total() > 0 {
                push_wrapped(
                    &mut lines,
                    &counts_summary(state.counts),
                    width,
                    Style::default(),
                );
            }
            if let VisitAvailability::ReadOnly { reason } = state.availability {
                push_wrapped(&mut lines, reason.sentence(), width, theme::muted());
            }
        }
        VisitAvailability::Ready => match state.coverage.status {
            DecisionDeltaStatus::FirstVisit => {
                lines.push(Line::styled("First visit", heading_style()));
                push_wrapped(
                    &mut lines,
                    "No earlier review baseline · no backlog was created.",
                    width,
                    theme::muted(),
                );
            }
            DecisionDeltaStatus::Continuing => {
                let heading = if state.counts.total() == 0 {
                    "No changes while away".to_owned()
                } else {
                    format!("{} changes while away", state.counts.total())
                };
                lines.push(Line::styled(
                    theme::clip_cells(&heading, width),
                    heading_style(),
                ));
                if state.counts.total() > 0 {
                    push_wrapped(
                        &mut lines,
                        &counts_summary(state.counts),
                        width,
                        Style::default(),
                    );
                }
            }
            DecisionDeltaStatus::CursorExpired
            | DecisionDeltaStatus::CursorInvalid
            | DecisionDeltaStatus::CursorInvalidated => {
                lines.push(Line::styled("While away · baseline reset", heading_style()));
                push_wrapped(
                    &mut lines,
                    "Earlier changes cannot be compared · no backlog was fabricated.",
                    width,
                    theme::muted(),
                );
            }
            DecisionDeltaStatus::InvalidCurrentView => {
                lines.push(Line::styled("While away unavailable", heading_style()));
                push_wrapped(
                    &mut lines,
                    "History identity is unavailable · nothing was marked reviewed.",
                    width,
                    theme::muted(),
                );
            }
        },
    }
    if let Some(note) = state.partial_note() {
        push_wrapped(&mut lines, note, width, theme::muted());
    }
    if let Some(notice) = state.notice.as_deref() {
        push_wrapped(&mut lines, notice, width, theme::muted());
    }
    let mut hints = Vec::new();
    if state.availability.is_ready() {
        if state.can_acknowledge_displayed() {
            hints.push(format!("M {}", state.mark_displayed_label().to_lowercase()));
        }
        if state.can_undo() {
            hints.push("U undo".into());
        }
    }
    if state.has_details() {
        hints.push("Enter details".into());
    }
    if state.availability.is_ready()
        && state.can_acknowledge_displayed()
        && state.counts.total() > 0
    {
        let reviewed = state
            .groups
            .values()
            .map(VisitGroupView::reviewed_retained)
            .sum::<usize>();
        if reviewed > 0 {
            hints.push(format!("{reviewed} reviewed"));
        }
    }
    if !hints.is_empty() {
        push_wrapped(&mut lines, &hints.join(" · "), width, theme::muted());
    }
    lines
}

/// Draw the compact While away panel into an area owned by Home or a layout.
pub fn draw_summary(frame: &mut Frame, area: Rect, state: &VisitState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = usize::from(area.width.saturating_sub(2)).max(1);
    let height = usize::from(area.height.saturating_sub(2)).max(1);
    let mut lines = compact_lines(state, width);
    lines.truncate(height);
    frame.render_widget(
        Paragraph::new(lines).block(components::pane(" While away ")),
        area,
    );
}

fn reviewed_line_text(record: &VisitReviewedRecord) -> String {
    let summary = match record.scope {
        VisitReviewedScope::DisplayedChanges => {
            let counts = counts_summary(record.counts);
            if counts.is_empty() {
                "Displayed changes".into()
            } else {
                format!("Displayed changes · {counts}")
            }
        }
        VisitReviewedScope::Group(_) => {
            format!("{} · {}", record.scope.label(), record.entry_count)
        }
        VisitReviewedScope::Entry(group) => {
            format!("{} · {}", record.scope.label(), group_label(group))
        }
    };
    let mut text = format!("Reviewed {} change(s)", record.entry_count);
    if !summary.is_empty() {
        text.push_str(" · ");
        text.push_str(&summary);
    }
    if record.undone {
        text.push_str(" · undone");
    }
    text
}

fn entry_lines(entry: &VisitEntry, selected: bool, width: usize) -> Vec<Line<'static>> {
    let marker = if selected { "› " } else { "  " };
    let selection = components::rich_selection();
    let title_style = if selected {
        selection
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let reviewed_tag = if entry.reviewed { " · Reviewed" } else { "" };
    let title = format!("{marker}{}{}", entry.subject.task, reviewed_tag);
    let mut lines = vec![Line::styled(theme::clip_cells(&title, width), title_style)];
    let mut meta_parts = Vec::new();
    if !entry.subject.owner.is_empty() {
        meta_parts.push(entry.subject.owner.clone());
    }
    if !entry.subject.reason.is_empty() {
        meta_parts.push(entry.subject.reason.clone());
    }
    meta_parts.push(human_time(entry.observed_at_unix_ns));
    let meta = format!("    {}", meta_parts.join(" · "));
    for line in theme::wrap_cells(&meta, width).into_iter().take(2) {
        lines.push(Line::styled(
            line,
            if selected { selection } else { theme::muted() },
        ));
    }
    if let Some(note) = entry
        .subject
        .note
        .as_deref()
        .filter(|note| !note.is_empty())
    {
        for line in theme::wrap_cells(&format!("    {note}"), width)
            .into_iter()
            .take(1)
        {
            lines.push(Line::styled(line, theme::muted()));
        }
    }
    lines
}

fn detail_lines(state: &VisitState, width: usize, height: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    if matches!(
        state.availability,
        VisitAvailability::Loading | VisitAvailability::Damaged { .. }
    ) || matches!(
        state.coverage.status,
        DecisionDeltaStatus::InvalidCurrentView
    ) {
        let mut lines = status_lines(state, width);
        lines.truncate(height.max(1));
        return lines;
    }
    let rows = state.detail_rows();
    if rows.is_empty() {
        let mut lines = status_lines(state, width);
        lines.truncate(height.max(1));
        return lines;
    }
    let mut leading = Vec::new();
    if let VisitAvailability::ReadOnly { reason } = state.availability {
        push_wrapped(&mut leading, reason.sentence(), width, theme::muted());
    }
    if let Some(note) = state.partial_note() {
        push_wrapped(&mut leading, note, width, theme::muted());
    }
    if let Some(notice) = state.notice.as_deref() {
        push_wrapped(&mut leading, notice, width, theme::muted());
    }
    let leading_len = leading.len();
    let mut blocks: Vec<(usize, Vec<Line<'static>>)> = Vec::with_capacity(rows.len());
    for (row_index, row) in rows.iter().enumerate() {
        let selected = row_index == state.selected;
        let lines = match row {
            DetailRow::GroupHeader(group) => {
                let view = state.groups.get(group);
                let count = view.map_or(0, |view| view.count);
                let retained = view.map_or(0, VisitGroupView::retained_count);
                let collapsed = state.collapsed.contains(group);
                let marker = if selected { "› " } else { "  " };
                let fold = if collapsed { "▸ " } else { "▾ " };
                let mut title = format!("{marker}{fold}{} · {count}", group_heading(*group));
                if retained < count {
                    title.push_str(&format!(" · showing {retained}"));
                }
                let style = if selected {
                    components::rich_selection()
                } else {
                    heading_style()
                };
                vec![Line::styled(theme::clip_cells(&title, width), style)]
            }
            DetailRow::Entry(group, index) => {
                let Some(entry) = state
                    .groups
                    .get(group)
                    .and_then(|view| view.entries.get(*index))
                else {
                    continue;
                };
                entry_lines(entry, selected, width)
            }
            DetailRow::ReviewedHeader => {
                vec![Line::styled(
                    theme::clip_cells("Reviewed history", width),
                    heading_style(),
                )]
            }
            DetailRow::Reviewed(index) => {
                let Some(record) = state.reviewed_history.get(*index) else {
                    continue;
                };
                let marker = if selected { "› " } else { "  " };
                let style = if selected {
                    components::rich_selection()
                } else if record.undone {
                    theme::muted()
                } else {
                    Style::default()
                };
                let mut lines = vec![Line::styled(
                    theme::clip_cells(&format!("{marker}{}", reviewed_line_text(record)), width),
                    style,
                )];
                let mut meta = human_time(record.acknowledged_at_unix_ns);
                if record.can_undo && !record.undone {
                    meta.push_str(" · U undo");
                }
                lines.push(Line::styled(
                    theme::clip_cells(&format!("    {meta}"), width),
                    theme::muted(),
                ));
                lines
            }
        };
        blocks.push((row_index, lines));
    }
    let mut prefix = vec![0usize; blocks.len()];
    let mut total = leading_len;
    for (index, (_, lines)) in blocks.iter().enumerate() {
        prefix[index] = total;
        total += lines.len() + 1;
    }
    let selected_start = blocks
        .iter()
        .position(|(row, _)| *row == state.selected)
        .map_or(leading_len, |index| prefix[index]);
    let max_start = total.saturating_sub(height.max(1));
    let start = state.detail_scroll.min(max_start).min(selected_start);
    let end = start + height.max(1);
    let mut lines = Vec::new();
    let mut cursor = 0usize;
    for line in leading {
        if cursor >= start && cursor < end {
            lines.push(line);
        }
        cursor += 1;
    }
    for (_, block) in blocks {
        for line in block {
            if cursor >= start && cursor < end {
                lines.push(line);
            }
            cursor += 1;
        }
        cursor += 1;
    }
    lines.truncate(height.max(1));
    lines
}

/// Draw the drill-down detail inside an area owned by the shell/detail route.
pub fn draw_detail(frame: &mut Frame, area: Rect, state: &VisitState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = usize::from(area.width.saturating_sub(2)).max(1);
    let height = usize::from(area.height.saturating_sub(2)).max(1);
    let lines = detail_lines(state, width, height);
    frame.render_widget(
        Paragraph::new(lines).block(components::pane(" While away ")),
        area,
    );
}

fn footer_hints(state: &VisitState) -> Vec<(&'static str, &'static str)> {
    let mut hints = vec![("Esc", "back"), ("↑↓", "move"), ("Enter", "fold")];
    if state.availability.is_ready() {
        if state.latest_undo_id().is_some() {
            hints.push(("U", "undo"));
        }
        if state.can_acknowledge_displayed() {
            hints.push(("M", state.mark_displayed_label()));
        }
        hints.push(("m", "review selected"));
    }
    hints
}

/// Full-screen drill-down rendering. Requires the same minimum terminal size as
/// the rest of the decision surfaces; smaller frames show the resize notice.
pub fn draw(frame: &mut Frame, state: &VisitState) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        theme::resize_notice(frame, "60×18 or larger");
        return;
    }
    frame.render_widget(
        ratatui::widgets::Block::default().style(crate::surface(theme::palette().canvas)),
        area,
    );
    let header = Rect::new(area.x, area.y, area.width, 1);
    let footer = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    let brand = " Agenturm · While away";
    let brand_width = brand.width() as u16;
    let [left, right] = ratatui::layout::Layout::horizontal([
        ratatui::layout::Constraint::Length(brand_width),
        ratatui::layout::Constraint::Fill(1),
    ])
    .areas(header);
    frame.render_widget(Paragraph::new(brand).style(heading_style()), left);
    let status = state.header_status();
    if !status.is_empty() {
        let width = usize::from(right.width.saturating_sub(1));
        frame.render_widget(
            Paragraph::new(theme::clip_cells(&status, width))
                .right_aligned()
                .style(theme::muted()),
            right,
        );
    }
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(2),
    );
    draw_detail(frame, body, state);
    let line = components::hints(footer, &footer_hints(state), |_, _| {});
    frame.render_widget(Paragraph::new(line).style(theme::footer()), footer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::decision_delta::{DecisionDeltaReason, RecoveryIdentity};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::exception_candidates::{
        ExceptionCandidateId, ExceptionCategory, ExceptionIdentityAnchor, ExceptionKind,
        ExceptionScope,
    };
    use agenturm_kernel::verification_outcome::OutcomeScopeKey;

    fn source() -> ExtensionId {
        ExtensionId::parse("harness.visits-ui").unwrap()
    }

    fn scope(session: &str) -> ExceptionScope {
        ExceptionScope {
            source_id: source(),
            session_id: Some(session.into()),
            worker_id: None,
            turn_id: Some("turn-a".into()),
        }
    }

    fn candidate(session: &str, event_id: &str) -> ExceptionCandidateId {
        let kind = ExceptionKind::PendingRequest;
        ExceptionCandidateId {
            category: ExceptionCategory::NeedsResponse,
            kind,
            scope: scope(session),
            anchor: ExceptionIdentityAnchor::Fact {
                event_id: event_id.into(),
                revision: 1,
            },
        }
    }

    fn coverage(status: DecisionDeltaStatus) -> DecisionDeltaCoverage {
        DecisionDeltaCoverage {
            status,
            snapshot_id: ReadSnapshot::new(10, None),
            current_sequence: 10,
            cursor_sequence: None,
            page_truncated: false,
            collection_truncated: false,
            history_partial: false,
            entries_truncated: false,
            cursor_revisions_truncated: false,
            ignored_revisions: 0,
            reasons: Vec::new(),
        }
    }

    fn entry(
        group: DecisionChangeGroup,
        identity: DecisionCursorIdentity,
        revision: u64,
        task: &str,
        reviewed: bool,
    ) -> VisitEntry {
        VisitEntry {
            group,
            identity,
            revision,
            stable_sequence: 5,
            observed_at_unix_ns: Some(1_700_000_000_000_000_000),
            subject: VisitSubject {
                task: task.into(),
                owner: "project · runtime".into(),
                reason: "Waiting for your response".into(),
                note: None,
            },
            reviewed,
        }
    }

    fn displayed(entries: Vec<VisitScopedEntry>) -> VisitDisplayedScope {
        let counts = VisitCounts {
            new_waits: 1,
            finishes: 1,
            recoveries: 1,
            verification_gaps: 1,
        };
        VisitDisplayedScope {
            history_identity: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            snapshot_id: ReadSnapshot::new(10, None),
            baseline: None,
            entries,
            next_cursor: Some(
                DecisionCursor::new(
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    ReadSnapshot::new(10, None),
                    10,
                )
                .unwrap(),
            ),
            coverage_complete: true,
            counts,
            entries_truncated: false,
        }
    }

    fn sample_state() -> VisitState {
        let wait = candidate("session-wait", "secret-event-id");
        let finish = candidate("session-finish", "secret-finish-event");
        let fact = agenturm_kernel::work_summary::FactRef {
            source_id: source(),
            session_id: Some("session-recover".into()),
            worker_id: None,
            turn_id: None,
            operation_id: None,
            event_id: "secret-recovery-event".into(),
            revision: 1,
            observed_at_unix_ns: Some(20),
            snapshot_id: None,
        };
        let recovery = RecoveryIdentity::from_fact(&fact, None).unwrap();
        let gap_scope = OutcomeScopeKey {
            source_id: source(),
            session_id: "session-gap".into(),
            worker_id: None,
            turn_id: None,
        };
        let gap = agenturm_kernel::decision_delta::VerificationGapIdentity::new(
            gap_scope,
            None,
            agenturm_kernel::revision_verification::RevisionVerdict::RevisionOrCoverageUnknown,
            Some(agenturm_kernel::revision_verification::RevisionEvidenceGap::OrderingUnknown),
        );
        let identities = [
            (
                DecisionChangeGroup::NewWaits,
                DecisionCursorIdentity::NewWait(wait.clone()),
                1u64,
                "Fix the login redirect",
            ),
            (
                DecisionChangeGroup::Finishes,
                DecisionCursorIdentity::Finish(finish.clone()),
                1,
                "Add retry handling",
            ),
            (
                DecisionChangeGroup::Recoveries,
                DecisionCursorIdentity::Recovery(recovery.clone()),
                1,
                "Retry the test run",
            ),
            (
                DecisionChangeGroup::VerificationGaps,
                DecisionCursorIdentity::VerificationGap(gap.clone()),
                1,
                "Ship the migration",
            ),
        ];
        let mut groups = BTreeMap::new();
        let mut scoped = Vec::new();
        for (group, identity, revision, task) in identities {
            scoped.push(VisitScopedEntry {
                group,
                identity: identity.clone(),
                revision,
            });
            groups.insert(
                group,
                VisitGroupView {
                    group,
                    count: 1,
                    entries: vec![entry(group, identity, revision, task, false)],
                    truncated: false,
                },
            );
        }
        let history = vec![VisitReviewedRecord {
            id: 2,
            acknowledged_at_unix_ns: Some(1_700_000_100_000_000_000),
            scope: VisitReviewedScope::DisplayedChanges,
            counts: VisitCounts {
                new_waits: 1,
                finishes: 1,
                ..VisitCounts::default()
            },
            entry_count: 2,
            undone: false,
            can_undo: true,
        }];
        VisitState::new(
            VisitAvailability::Ready,
            coverage(DecisionDeltaStatus::Continuing),
            VisitCounts {
                new_waits: 1,
                finishes: 1,
                recoveries: 1,
                verification_gaps: 1,
            },
            groups,
            history,
            displayed(scoped),
        )
    }

    fn rendered(state: &VisitState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, state)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_summary(state: &VisitState, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw_summary(frame, frame.area(), state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn compact_summary_shows_counts_and_never_renders_raw_identities() {
        let state = sample_state();
        let text = flat(&render_summary(&state, 70, 12));
        assert!(text.contains("4 changes while away"), "{text}");
        assert!(text.contains("1 waiting · 1 finished · 1 recovered · 1 needs verification"));
        assert!(text.contains("Enter details"));
        assert!(text.contains("M mark reviewed"));
        assert!(text.contains("U undo"));
        assert!(!text.contains("secret-event-id"));
        assert!(!text.contains("secret-finish-event"));
        assert!(!text.contains("session-wait"));
        assert!(!text.contains("aaaaaaaa"));
    }

    #[test]
    fn detail_drilldown_shows_groups_entries_and_reviewed_history() {
        let mut state = sample_state();
        state.set_notice("Reviewed 2 changes · Undo available");
        let event = state.handle_key(KeyCode::Enter);
        assert_eq!(event, VisitEvent::OpenDetail);
        assert_eq!(state.view, VisitView::Detail);
        let text = flat(&rendered(&state, 90, 50));
        assert!(text.contains("New waits · 1"), "{text}");
        assert!(text.contains("Fix the login redirect"));
        assert!(text.contains("project · runtime"));
        assert!(text.contains("Waiting for your response"));
        assert!(text.contains("Finished · 1"));
        assert!(text.contains("Recoveries · 1"));
        assert!(text.contains("Verification gaps · 1"));
        assert!(text.contains("Reviewed history"));
        assert!(text.contains("Reviewed 2 change(s)"));
        assert!(text.contains("U undo"));
        assert!(!text.contains("secret-event-id"));
        assert!(!text.contains("session-recover"));
    }

    #[test]
    fn explicit_keys_emit_exact_displayed_scope_requests_and_opening_is_read_only() {
        let state = sample_state();
        let before = state.clone();
        let _ = render_summary(&state, 70, 12);
        let _ = rendered(&state, 90, 50);
        assert_eq!(
            state, before,
            "drawing must not mutate state or acknowledge"
        );

        let mut compact = sample_state();
        let event = compact.handle_key(KeyCode::Char('M'));
        let VisitEvent::Acknowledge(request) = event else {
            panic!("expected acknowledge request");
        };
        assert_eq!(request.scope, VisitAckScope::DisplayedChanges);
        assert_eq!(request.displayed.entries.len(), 4);
        assert_eq!(
            request.displayed.history_identity,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(request.displayed.snapshot_id, ReadSnapshot::new(10, None));

        let mut detail = sample_state();
        detail.handle_key(KeyCode::Enter);
        // Select the first entry (New waits entry).
        detail.handle_key(KeyCode::Down);
        let event = detail.handle_key(KeyCode::Char('m'));
        let VisitEvent::Acknowledge(request) = event else {
            panic!("expected selected entry request");
        };
        assert_eq!(
            request.scope,
            VisitAckScope::Entry {
                group: DecisionChangeGroup::NewWaits,
                identity: DecisionCursorIdentity::NewWait(candidate(
                    "session-wait",
                    "secret-event-id"
                )),
                revision: 1,
            }
        );

        let event = detail.handle_key(KeyCode::Char('U'));
        let VisitEvent::Undo(request) = event else {
            panic!("expected undo request");
        };
        assert_eq!(request.record_id, 2);
        assert_eq!(request.expected_baseline, None);

        let event = detail.handle_key(KeyCode::Esc);
        assert_eq!(event, VisitEvent::Back);
        assert_eq!(detail.view, VisitView::Compact);
    }

    #[test]
    fn first_visit_and_partial_states_do_not_fabricate_changes_or_enable_unsafe_actions() {
        let first = VisitState::new(
            VisitAvailability::Ready,
            coverage(DecisionDeltaStatus::FirstVisit),
            VisitCounts::default(),
            BTreeMap::new(),
            Vec::new(),
            VisitDisplayedScope {
                history_identity: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                snapshot_id: ReadSnapshot::new(10, None),
                baseline: None,
                entries: Vec::new(),
                next_cursor: Some(
                    DecisionCursor::new(
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        ReadSnapshot::new(10, None),
                        10,
                    )
                    .unwrap(),
                ),
                coverage_complete: true,
                counts: VisitCounts::default(),
                entries_truncated: false,
            },
        );
        let text = flat(&render_summary(&first, 70, 10));
        assert!(text.contains("First visit"));
        assert!(text.contains("No earlier review baseline"));
        assert!(text.contains("M start tracking"));
        assert!(!text.contains("changes while away"));

        let mut partial = sample_state();
        partial.coverage.page_truncated = true;
        partial.displayed.coverage_complete = false;
        let text = flat(&render_summary(&partial, 70, 14));
        assert!(text.contains("Partial history"));
        assert!(!text.contains("M mark reviewed"));
        assert_eq!(partial.handle_key(KeyCode::Char('M')), VisitEvent::None);
        partial.handle_key(KeyCode::Enter);
        // Entry-level review remains reachable while the list is partial.
        partial.handle_key(KeyCode::Down);
        assert!(matches!(
            partial.handle_key(KeyCode::Char('m')),
            VisitEvent::Acknowledge(_)
        ));
    }

    #[test]
    fn read_only_and_damaged_states_render_fallback_and_disable_writes() {
        let mut state = sample_state();
        state.availability = VisitAvailability::ReadOnly {
            reason: VisitStateIssue::ReadOnlyMode,
        };
        let text = flat(&render_summary(&state, 70, 12));
        assert!(text.contains("Read-only"));
        assert!(text.contains("changes are shown but cannot be marked reviewed"));
        assert!(!text.contains("M mark reviewed"));
        assert_eq!(state.handle_key(KeyCode::Char('M')), VisitEvent::None);
        assert_eq!(state.handle_key(KeyCode::Char('u')), VisitEvent::None);
        // Read-only mode still permits drill-down inspection of displayed rows.
        assert_eq!(state.handle_key(KeyCode::Enter), VisitEvent::OpenDetail);
        let detail = flat(&rendered(&state, 90, 50));
        assert!(detail.contains("New waits · 1"));
        assert!(detail.contains("Fix the login redirect"));
        assert!(detail.contains("cannot be marked reviewed"));
        assert!(!detail.contains("M Mark reviewed"));

        let mut damaged = sample_state();
        damaged.availability = VisitAvailability::Damaged {
            reason: VisitStateIssue::CorruptState,
        };
        let text = flat(&render_summary(&damaged, 70, 12));
        assert!(text.contains("Review state unavailable"));
        assert!(text.contains("nothing was marked reviewed"));
        assert_eq!(damaged.handle_key(KeyCode::Char('M')), VisitEvent::None);

        let text = flat(&rendered(&damaged, 70, 24));
        assert!(text.contains("Review state unavailable"));
    }

    #[test]
    fn fold_and_selection_stay_bounded_and_reviewed_rows_are_not_ack_targets() {
        let mut state = sample_state();
        state.handle_key(KeyCode::Enter);
        assert_eq!(state.selected, 0);
        // Fold first group, selection remains on header and its entry is hidden.
        state.handle_key(KeyCode::Enter);
        assert!(state.collapsed.contains(&DecisionChangeGroup::NewWaits));
        let rows_before = state.detail_rows().len();
        state.handle_key(KeyCode::Down);
        assert!(state.selected < rows_before);
        let last = state.detail_rows().len().saturating_sub(1);
        state.handle_key(KeyCode::End);
        assert_eq!(state.selected, last);
        // Last row is a reviewed history record; `m` does not acknowledge it.
        assert_eq!(state.handle_key(KeyCode::Char('m')), VisitEvent::None);
        state.handle_key(KeyCode::Down);
        assert_eq!(state.selected, last);
        // Escape restores compact view.
        assert_eq!(state.handle_key(KeyCode::Esc), VisitEvent::Back);
        assert_eq!(state.view, VisitView::Compact);
    }

    #[test]
    fn first_visit_cursor_invalidation_and_reasons_are_visible_without_ids() {
        let mut state = sample_state();
        state.coverage = coverage(DecisionDeltaStatus::CursorInvalidated);
        state.coverage.reasons = vec![
            DecisionDeltaReason::HistoryIdentityChanged,
            DecisionDeltaReason::PartialRetainedHistory,
        ];
        state.coverage.history_partial = true;
        state.counts = VisitCounts::default();
        state.groups.clear();
        state.reviewed_history.clear();
        let text = flat(&render_summary(&state, 70, 14));
        assert!(text.contains("baseline reset"));
        assert!(text.contains("no backlog was fabricated"));
        assert!(!text.contains("secret-event-id"));
    }
}
