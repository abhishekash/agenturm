//! Decision-first Home presenter.
//!
//! This module composes the reusable decision-first Home layout (B1), the
//! plain-language decision copy (B2), the navigation/place-preserving state
//! (B3), and the existing bounded ER queue/model/routes into one presenter.
//! Typed page inputs supply the queue, exact candidate records (for copy and
//! facts), optional safe owner labels, explicit saved/live chrome text, and
//! explicit bounded-history/refresh state.
//!
//! Ordinary rows show the task, a safe context, the primary reason beside the
//! decision status, and the one action `Enter` activates. Empty groups are
//! hidden by the layout. The selected preview exposes lifecycle, verification
//! and availability separately; technical details stay in [`DecisionCopy`]
//! behind the integration-owned `#` action. Selection is keyed to exact
//! source/session/worker identity, filters and refresh pending marks come from
//! `DecisionNavigation`, and Enter emits the same typed action the row
//! advertises. Esc emits the navigation's typed exit request so the caller can
//! preserve no-exception, Agents and History flows.
//!
//! No raw source, session, worker, turn, event, operation or payload text is
//! painted here. The existing opt-in evidence inbox remains untouched for
//! comparison and migration through [`DecisionHomeInput::from_inbox_state`].

// This isolated feature module is wired into the shared shell by the
// integration owner; keep its typed API lint-clean until that pass lands.
#![allow(dead_code)]

use std::collections::BTreeMap;

use agenturm_kernel::evidence_contracts::{CaptureReason, CaptureState, EvidenceBasis};
use agenturm_kernel::exception_candidates::{
    ExceptionCandidate, ExceptionCandidateId, ExceptionCategory, ExceptionDetail, ExceptionKind,
    ExceptionReduction, ExceptionScope,
};
use agenturm_kernel::revision_verification::{RevisionVerdict, RevisionVerificationReduction};
use agenturm_kernel::verification_outcome::OutcomeScopeKey;
use agenturm_kernel::work_summary::{ChangeEvidence, CheckResult, VerificationStatus};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;

use super::decision_copy::{DecisionCopy, DecisionInput};
use super::decision_navigation::{
    DecisionExit, DecisionExitRoute, DecisionNavigation, DecisionOwnerKey, DecisionPendingChanges,
    DecisionPlace,
};
use super::model::InboxOwner;
use super::{
    InboxAction, InboxActionRequest, InboxAvailability, InboxCatalog, InboxDetailRequest,
    InboxDetailResponse, InboxEvent, InboxFilter, InboxItem, InboxOwnerKey, InboxPresentation,
    InboxQueue, InboxRouteLookup, InboxStaleRejection, InboxState,
};
use crate::workspace::command_center::decision_layout::{
    DecisionChrome, DecisionHome, DecisionLayoutState, DecisionRow, DecisionSectionKind,
    draw as draw_layout,
};

/// Key advertised beside the one typed action on each decision row. Enter
/// emits exactly that action through [`DecisionHomePresenter::handle_key`].
pub const ACTION_KEY: &str = "Enter";

/// Typed copy enrichments supplied by the page projection for one exact
/// candidate. All fields mirror B2's typed copy inputs; missing values stay
/// explicit unknowns rather than inferred facts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecisionHomeFacts {
    pub revision_verdict: Option<RevisionVerdict>,
    pub check_result: Option<CheckResult>,
    pub capture_state: Option<CaptureState>,
    pub capture_reasons: Vec<CaptureReason>,
    pub evidence_basis: Option<EvidenceBasis>,
    pub change_evidence: Option<ChangeEvidence>,
    pub history_truncated: bool,
}

impl DecisionHomeFacts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_revision(mut self, verdict: RevisionVerdict) -> Self {
        self.revision_verdict = Some(verdict);
        self
    }

    pub fn with_check_result(mut self, result: CheckResult) -> Self {
        self.check_result = Some(result);
        self
    }

    pub fn with_capture_state(mut self, state: CaptureState) -> Self {
        self.capture_state = Some(state);
        self
    }

    pub fn with_capture_reasons(mut self, reasons: &[CaptureReason]) -> Self {
        self.capture_reasons = reasons.to_vec();
        self
    }

    pub fn with_evidence_basis(mut self, basis: EvidenceBasis) -> Self {
        self.evidence_basis = Some(basis);
        self
    }

    pub fn with_change_evidence(mut self, evidence: ChangeEvidence) -> Self {
        self.change_evidence = Some(evidence);
        self
    }

    pub fn with_history_truncated(mut self, truncated: bool) -> Self {
        self.history_truncated = truncated;
        self
    }
}

/// One exact candidate plus its typed copy enrichments. Candidate IDs (never
/// title joins) key these records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomeCandidate {
    pub candidate: ExceptionCandidate,
    pub facts: DecisionHomeFacts,
}

impl DecisionHomeCandidate {
    pub fn new(candidate: ExceptionCandidate) -> Self {
        Self {
            candidate,
            facts: DecisionHomeFacts::default(),
        }
    }

    pub fn with_facts(candidate: ExceptionCandidate, facts: DecisionHomeFacts) -> Self {
        Self { candidate, facts }
    }
}

/// Typed inputs for one decision-first Home page.
///
/// `queue` and `availability` are the existing bounded ER presenter output.
/// `candidates` supplies exact candidate records for B2 copy and B2 details;
/// `owners` optionally supplies already-safe owner labels keyed by exact
/// owner identity (when absent, labels are parsed from the existing queue's
/// resolved owner line). `source_label` is a safe chrome label such as "Live"
/// or "Saved history", never a raw source key. `refresh_pending` and
/// `history_truncated` are explicit page facts, never inferred from wall
/// clock or missing rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomeInput {
    pub queue: InboxQueue,
    pub availability: InboxAvailability,
    pub candidates: BTreeMap<ExceptionCandidateId, DecisionHomeCandidate>,
    pub owners: BTreeMap<InboxOwnerKey, InboxOwner>,
    pub source_label: String,
    pub refresh_pending: bool,
    pub history_truncated: bool,
}

impl DecisionHomeInput {
    pub fn new(queue: InboxQueue, availability: InboxAvailability) -> Self {
        Self {
            queue,
            availability,
            candidates: BTreeMap::new(),
            owners: BTreeMap::new(),
            source_label: String::new(),
            refresh_pending: false,
            history_truncated: false,
        }
    }

    /// Build the typed page input from one bounded ER reduction and its exact
    /// catalog/routes. All retained candidates are copied with id-keyed lookup
    /// so later composition remains exact even if the queue groups candidates.
    pub fn from_reduction(
        reduction: &ExceptionReduction,
        catalog: &InboxCatalog,
        routes: &InboxRouteLookup,
        availability: InboxAvailability,
    ) -> Self {
        let queue = InboxQueue::build(reduction, catalog, routes);
        let mut candidates = BTreeMap::new();
        for candidate in &reduction.candidates {
            candidates.insert(
                candidate.id.clone(),
                DecisionHomeCandidate::new(candidate.clone()),
            );
        }
        let mut input = Self::new(queue, availability);
        input.candidates = candidates;
        input
    }

    /// Seed from an existing opt-in inbox projection while carrying the exact
    /// candidate records alongside it. Existing navigation place metadata can
    /// be migrated with [`DecisionHomePresenter::from_inbox_state`].
    pub fn from_inbox_state(state: &InboxState, candidates: &[ExceptionCandidate]) -> Self {
        let mut input = Self::new(state.queue().clone(), state.availability().clone());
        for candidate in candidates {
            input.candidates.insert(
                candidate.id.clone(),
                DecisionHomeCandidate::new(candidate.clone()),
            );
        }
        input
    }

    /// Add one exact candidate record using default (unknown) facts.
    pub fn with_candidate(mut self, candidate: ExceptionCandidate) -> Self {
        self.candidates
            .insert(candidate.id.clone(), DecisionHomeCandidate::new(candidate));
        self
    }

    /// Add one exact candidate record with typed copy enrichments.
    pub fn with_candidate_facts(
        mut self,
        candidate: ExceptionCandidate,
        facts: DecisionHomeFacts,
    ) -> Self {
        self.candidates.insert(
            candidate.id.clone(),
            DecisionHomeCandidate::with_facts(candidate, facts),
        );
        self
    }

    /// Replace facts for an existing exact candidate. Unknown IDs are ignored
    /// because candidate identity is never guessed from a title or owner.
    pub fn with_facts(
        mut self,
        candidate_id: ExceptionCandidateId,
        facts: DecisionHomeFacts,
    ) -> Self {
        if let Some(entry) = self.candidates.get_mut(&candidate_id) {
            entry.facts = facts;
        }
        self
    }

    /// Supply safe display labels for one exact owner identity.
    pub fn with_owner(
        mut self,
        source_id: impl Into<String>,
        session_id: impl Into<String>,
        worker_id: Option<&str>,
        owner: InboxOwner,
    ) -> Self {
        self.owners
            .insert(InboxOwnerKey::new(source_id, session_id, worker_id), owner);
        self
    }

    pub fn with_owners(mut self, owners: BTreeMap<InboxOwnerKey, InboxOwner>) -> Self {
        self.owners = owners;
        self
    }

    pub fn with_source_label(mut self, label: impl Into<String>) -> Self {
        self.source_label = label.into();
        self
    }

    pub fn with_refresh_pending(mut self, pending: bool) -> Self {
        self.refresh_pending = pending;
        self
    }

    pub fn with_history_truncated(mut self, truncated: bool) -> Self {
        self.history_truncated = truncated;
        self
    }

    /// Attach revision-aware verdicts by exact scope from an existing
    /// revision-verification reduction. Only candidates with an exact matching
    /// `OutcomeScopeKey` receive a verdict; unmatched scopes stay unknown.
    pub fn with_revision_verification(mut self, reduction: &RevisionVerificationReduction) -> Self {
        for entry in self.candidates.values_mut() {
            let Some(session_id) = entry.candidate.scope.session_id.as_deref() else {
                continue;
            };
            let scope = OutcomeScopeKey {
                source_id: entry.candidate.scope.source_id.clone(),
                session_id: session_id.to_owned(),
                worker_id: entry.candidate.scope.worker_id.clone(),
                turn_id: entry.candidate.scope.turn_id.clone(),
            };
            if let Some(scoped) = reduction.scope(&scope) {
                entry.facts.revision_verdict = Some(scoped.verdict);
            }
        }
        self
    }
}

/// One composited ordinary row. The typed identity fields are used for
/// exact selection and action matching only; rendering uses the layout's safe
/// display labels and never paints them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomeRow {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub owner: DecisionOwnerKey,
    pub owner_key: InboxOwnerKey,
    /// Operator-facing section heading this row is grouped under.
    pub section: &'static str,
    pub category: ExceptionCategory,
    /// The exact typed action advertised on the row; Enter emits this action.
    pub action: InboxAction,
    /// B2 copy for the row. Technical details stay inside `copy.details` and
    /// are not painted by the decision-first Home layout.
    pub copy: DecisionCopy,
}

/// Composed, read-only view over one decision-first Home page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomeView {
    home: DecisionHome,
    rows: Vec<DecisionHomeRow>,
    selected: Option<usize>,
    source_label: String,
    count_scope: String,
    pending_refresh: bool,
    notice: Option<String>,
    message_line: String,
    empty_message: String,
    show_references: bool,
}

impl DecisionHomeView {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn rows(&self) -> &[DecisionHomeRow] {
        &self.rows
    }

    pub fn row(&self, index: usize) -> Option<&DecisionHomeRow> {
        self.rows.get(index)
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&DecisionHomeRow> {
        self.selected.and_then(|index| self.rows.get(index))
    }

    pub fn selected_copy(&self) -> Option<&DecisionCopy> {
        self.selected_row().map(|row| &row.copy)
    }

    pub fn source_label(&self) -> &str {
        &self.source_label
    }

    /// Count/filter/coverage scope line, separate from the pending refresh
    /// marker so callers and tests can inspect each fact.
    pub fn count_scope(&self) -> &str {
        &self.count_scope
    }

    pub fn pending_refresh(&self) -> bool {
        self.pending_refresh
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Combined single-line message rendered by the layout beneath the header.
    pub fn message_line(&self) -> &str {
        &self.message_line
    }

    pub fn empty_message(&self) -> &str {
        &self.empty_message
    }

    pub fn show_references(&self) -> bool {
        self.show_references
    }

    pub(crate) fn layout_home(&self) -> &DecisionHome {
        &self.home
    }

    fn chrome(&self) -> DecisionChrome<'_> {
        DecisionChrome {
            source: &self.source_label,
            message: Some(&self.message_line),
            notice: None,
            empty: Some(&self.empty_message),
        }
    }
}

/// Pure composition of a typed page input and the current navigation state.
pub fn compose(input: &DecisionHomeInput, navigation: &DecisionNavigation) -> DecisionHomeView {
    let queue = navigation.queue();
    let presentation = navigation.presentation();
    let hide_rows = matches!(
        presentation,
        InboxPresentation::Loading | InboxPresentation::Unauthorized { .. }
    );
    let visible_ids = navigation.visible_ids();
    let mut decision_sections: [Vec<DecisionRow>; 4] = std::array::from_fn(|_| Vec::new());
    let mut row_sections: [Vec<DecisionHomeRow>; 4] = std::array::from_fn(|_| Vec::new());

    if !hide_rows {
        for id in &visible_ids {
            let Some(item) = queue.item(id) else {
                continue;
            };
            let Some(owner_key) = inbox_owner_key(&item.scope) else {
                continue;
            };
            let entry = input.candidates.get(id);
            let copy = match entry {
                Some(entry) => copy_for_item(input, item, entry),
                None => fallback_copy(item),
            };
            let Some(section_kind) = section_for(item, entry, &copy) else {
                continue;
            };
            let owner_fields = resolve_owner_fields(input, item, &owner_key);
            let reason = if copy.reason.trim().is_empty() {
                copy.status.to_owned()
            } else {
                copy.reason.trim().to_owned()
            };
            let lifecycle = Some(lifecycle_label(item.kind).to_owned());
            let verification = verification_label(item.kind, &copy);
            let coverage = coverage_text(&copy, item, queue);
            let action = item.action.label.clone();
            let decision_row = DecisionRow {
                key: owner_key.clone(),
                task: owner_fields.task,
                project: owner_fields.project,
                runtime: owner_fields.runtime,
                worker: owner_fields.worker,
                reason,
                action: action.clone(),
                action_key: ACTION_KEY.to_owned(),
                lifecycle,
                verification,
                recorded_time: Some(item.human_time.clone()),
                coverage: Some(coverage),
            };
            let row = DecisionHomeRow {
                candidate_id: item.id.clone(),
                scope: item.scope.clone(),
                owner: DecisionOwnerKey::from_item(item),
                owner_key,
                section: section_kind.label(),
                category: item.category,
                action: item.action.clone(),
                copy,
            };
            let slot = section_slot(section_kind);
            decision_sections[slot].push(decision_row);
            row_sections[slot].push(row);
        }
    }

    let mut section_iter = decision_sections.into_iter();
    let home = DecisionHome::compose(
        section_iter.next().unwrap_or_default(),
        section_iter.next().unwrap_or_default(),
        section_iter.next().unwrap_or_default(),
        section_iter.next().unwrap_or_default(),
    );
    let rows: Vec<DecisionHomeRow> = row_sections.into_iter().flatten().collect();
    let selected = navigation
        .selected_id()
        .and_then(|selected| rows.iter().position(|row| &row.candidate_id == selected));

    let source_label = safe_source_label(&input.source_label, queue);
    let counts = queue.counts();
    let filter = navigation.filter();
    let visible_len = visible_ids.len();
    let mut count_scope = match filter {
        InboxFilter::All => format!("All {} runs", counts.total()),
        InboxFilter::NeedsResponse => {
            format!("Needs you · {visible_len} of {} runs", counts.total())
        }
        InboxFilter::ReadyForReview => format!("Review · {visible_len} of {} runs", counts.total()),
        InboxFilter::Working => format!("Working · {visible_len} of {} runs", counts.total()),
        InboxFilter::CollectionAttention => format!("Capture · {visible_len} items"),
    };
    if matches!(presentation, InboxPresentation::Partial)
        || queue.coverage().is_partial()
        || input.history_truncated
    {
        count_scope.push_str(" · Partial history");
    }

    let pending_changes = navigation.has_pending_changes();
    let pending_refresh = pending_changes || input.refresh_pending;
    let notice = navigation.notice().map(str::to_owned);
    let message_line = compose_message_line(
        input.refresh_pending,
        pending_changes,
        &count_scope,
        notice.as_deref(),
    );

    let empty_message = if home.is_empty() {
        compose_empty_message(presentation, queue, filter, &visible_ids)
    } else {
        String::new()
    };

    DecisionHomeView {
        home,
        rows,
        selected,
        source_label,
        count_scope,
        pending_refresh,
        notice,
        message_line,
        empty_message,
        show_references: navigation.show_references(),
    }
}

/// Stateful presenter owning navigation and layout scroll state over typed
/// page inputs. Enter emits the advertised typed action; Esc returns the
/// navigation's typed exit request; filters and pending ordering stay owned by
/// `DecisionNavigation`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionHomePresenter {
    input: DecisionHomeInput,
    navigation: DecisionNavigation,
    layout: DecisionLayoutState,
    view: DecisionHomeView,
}

impl DecisionHomePresenter {
    pub fn new(input: DecisionHomeInput) -> Self {
        let navigation = DecisionNavigation::new(input.queue.clone(), input.availability.clone());
        Self::with_navigation(input, navigation)
    }

    /// Seed from an existing opt-in inbox projection, preserving its
    /// selection, filter, order, scroll and origin metadata through B3.
    pub fn from_inbox_state(state: &InboxState, candidates: &[ExceptionCandidate]) -> Self {
        let input = DecisionHomeInput::from_inbox_state(state, candidates);
        let navigation = DecisionNavigation::from_inbox_state(state);
        Self::with_navigation(input, navigation)
    }

    pub fn with_navigation(input: DecisionHomeInput, navigation: DecisionNavigation) -> Self {
        let view = compose(&input, &navigation);
        let mut presenter = Self {
            input,
            navigation,
            layout: DecisionLayoutState::default(),
            view,
        };
        presenter.ensure_selection();
        presenter
    }

    pub fn input(&self) -> &DecisionHomeInput {
        &self.input
    }

    pub fn navigation(&self) -> &DecisionNavigation {
        &self.navigation
    }

    pub fn navigation_mut(&mut self) -> &mut DecisionNavigation {
        &mut self.navigation
    }

    /// Restore the B3 origin after a decision-review detail route and
    /// recompose the ordinary Home view without changing the page input.
    pub fn restore_origin(&mut self) -> bool {
        let changed = self.navigation.back_to_origin();
        if changed {
            self.recompose();
        }
        changed
    }

    pub fn view(&self) -> &DecisionHomeView {
        &self.view
    }

    /// Apply a fresh bounded page projection. Selection follows the exact owner
    /// through B3, while order stays frozen and the count scope/pending marks
    /// are recomposed.
    pub fn update(&mut self, input: DecisionHomeInput) {
        self.navigation
            .apply_update(input.queue.clone(), input.availability.clone());
        self.input = input;
        self.recompose();
    }

    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.navigation.set_viewport(width, height);
    }

    pub fn set_text_input(&mut self, active: bool) {
        self.navigation.set_text_input(active);
    }

    pub fn presentation(&self) -> InboxPresentation {
        self.navigation.presentation()
    }

    pub fn pending_changes(&self) -> DecisionPendingChanges {
        self.navigation.pending_changes()
    }

    pub fn selected_row(&self) -> Option<&DecisionHomeRow> {
        self.view.selected_row()
    }

    pub fn selected_copy(&self) -> Option<&DecisionCopy> {
        self.view.selected_copy()
    }

    /// The exact typed action Enter will emit for the rendered selection, or
    /// `None` when the selection is not an actionable visible decision row.
    pub fn selected_action_request(&self) -> Option<InboxActionRequest> {
        let row = self.view.selected_row()?;
        let request = self.navigation.activation_request()?;
        (request.candidate_id == row.candidate_id
            && request.scope == row.scope
            && request.action == row.action)
            .then_some(request)
    }

    pub fn begin_detail_refresh(&self) -> Option<InboxDetailRequest> {
        self.navigation.begin_detail_refresh()
    }

    pub fn accept_detail_response(
        &mut self,
        request: &InboxDetailRequest,
        response: &InboxDetailResponse,
    ) -> Result<(), InboxStaleRejection> {
        let result = self.navigation.accept_detail_response(request, response);
        self.recompose();
        result
    }

    pub fn remember_place(&mut self) -> DecisionPlace {
        self.navigation.remember_place()
    }

    pub fn back(&mut self) -> bool {
        let changed = self.navigation.back();
        if changed {
            self.recompose();
        }
        changed
    }

    pub fn exit_request(&self) -> DecisionExit {
        self.navigation.exit_request()
    }

    pub fn set_exit_route(&mut self, route: DecisionExitRoute) {
        self.navigation.set_exit_route(route);
    }

    pub fn set_exit_owner(&mut self, owner: Option<DecisionOwnerKey>) {
        self.navigation.set_exit_owner(owner);
    }

    pub fn enter_from(&mut self, route: DecisionExitRoute, owner: Option<DecisionOwnerKey>) {
        self.navigation.enter_from(route, owner);
    }

    pub fn apply_pending_order(&mut self) -> bool {
        let changed = self.navigation.apply_pending_order();
        self.recompose();
        changed
    }

    pub fn set_filter(&mut self, filter: InboxFilter) {
        self.navigation.set_filter(filter);
        self.recompose();
    }

    pub fn select_id(&mut self, id: &ExceptionCandidateId) -> bool {
        let selected = self.navigation.select_id(id);
        self.recompose();
        selected
    }

    pub fn select_owner(&mut self, owner: &DecisionOwnerKey) -> bool {
        let selected = self.navigation.select_owner(owner);
        self.recompose();
        selected
    }

    pub fn toggle_references(&mut self) -> bool {
        let visible = self.navigation.toggle_references();
        self.view.show_references = visible;
        visible
    }

    /// Current composed message line beneath the header, for shell overlays
    /// that must merge into the same line instead of painting over it.
    pub fn message_line(&self) -> &str {
        self.view.message_line()
    }

    /// Render the decision-first Home into `frame`. The layout owns responsive
    /// compact/wide presentation and viewport offset; the presenter supplies
    /// the selected exact row and composed chrome.
    pub fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        self.navigation.set_viewport(area.width, area.height);
        self.layout.selected = self.view.selected.unwrap_or(0);
        let chrome = self.view.chrome();
        draw_layout(frame, self.view.layout_home(), &mut self.layout, chrome);
    }

    /// Handle one plain key. Enter emits the advertised typed action directly
    /// (no inspector round trip), Esc returns the navigation's typed Exit, and
    /// filters/references use B3 state. Text input suppresses all shortcuts.
    pub fn handle_key(&mut self, key: KeyCode) -> InboxEvent {
        if self.navigation.text_input() {
            return InboxEvent::None;
        }
        let event = match key {
            KeyCode::Enter => match self.selected_action_request() {
                Some(request) => InboxEvent::Activate(Box::new(request)),
                None => InboxEvent::None,
            },
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_row(false);
                InboxEvent::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_row(true);
                InboxEvent::None
            }
            KeyCode::Home => {
                self.select_row_index(0);
                InboxEvent::None
            }
            KeyCode::End => {
                let len = self.view.rows.len();
                if len > 0 {
                    self.select_row_index(len - 1);
                }
                InboxEvent::None
            }
            KeyCode::PageUp => {
                self.move_row(false);
                InboxEvent::None
            }
            KeyCode::PageDown => {
                self.move_row(true);
                InboxEvent::None
            }
            KeyCode::Tab => {
                self.move_section(true);
                InboxEvent::None
            }
            KeyCode::BackTab => {
                self.move_section(false);
                InboxEvent::None
            }
            KeyCode::Esc => self.navigation.handle_key(KeyCode::Esc),
            KeyCode::Char('f' | '0' | '1' | '2' | '3' | '4' | '#') => {
                self.navigation.handle_key(key)
            }
            _ => InboxEvent::None,
        };
        self.recompose();
        event
    }

    pub fn handle_key_event(&mut self, key: KeyEvent, text_input_active: bool) -> InboxEvent {
        if text_input_active || self.navigation.text_input() {
            return InboxEvent::None;
        }
        let Some(code) = crate::keymap::plain(key) else {
            return InboxEvent::None;
        };
        self.handle_key(code)
    }

    fn recompose(&mut self) {
        self.view = compose(&self.input, &self.navigation);
        self.ensure_selection();
    }

    fn ensure_selection(&mut self) {
        if !self.view.rows.is_empty() && self.view.selected.is_none() {
            let first = self.view.rows[0].candidate_id.clone();
            if self.navigation.select_id(&first) {
                self.view = compose(&self.input, &self.navigation);
            }
        }
        self.layout.selected = self.view.selected.unwrap_or(0);
    }

    fn move_row(&mut self, forward: bool) {
        let len = self.view.rows.len();
        if len == 0 {
            return;
        }
        let next = match (self.view.selected, forward) {
            (Some(index), true) => (index + 1) % len,
            (Some(index), false) => index.checked_sub(1).unwrap_or(len - 1),
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.select_row_index(next);
    }

    fn select_row_index(&mut self, index: usize) {
        if let Some(row) = self.view.rows.get(index) {
            let id = row.candidate_id.clone();
            self.navigation.select_id(&id);
        }
    }

    fn move_section(&mut self, forward: bool) {
        let rows = &self.view.rows;
        if rows.is_empty() {
            return;
        }
        let target = match self.view.selected {
            None => {
                if forward {
                    0
                } else {
                    rows.len() - 1
                }
            }
            Some(index) => {
                let section = rows[index].section;
                if forward {
                    rows.iter()
                        .enumerate()
                        .skip(index + 1)
                        .find(|(_, row)| row.section != section)
                        .map_or(0, |(position, _)| position)
                } else {
                    let mut start = index;
                    while start > 0 && rows[start - 1].section == section {
                        start -= 1;
                    }
                    if start == 0 {
                        let last = rows.len() - 1;
                        let last_section = rows[last].section;
                        let mut last_start = last;
                        while last_start > 0 && rows[last_start - 1].section == last_section {
                            last_start -= 1;
                        }
                        last_start
                    } else {
                        let previous_section = rows[start - 1].section;
                        let mut previous_start = start - 1;
                        while previous_start > 0
                            && rows[previous_start - 1].section == previous_section
                        {
                            previous_start -= 1;
                        }
                        previous_start
                    }
                }
            }
        };
        let id = rows[target].candidate_id.clone();
        self.navigation.select_id(&id);
    }
}

fn section_slot(kind: DecisionSectionKind) -> usize {
    DecisionSectionKind::PREFERRED_ORDER
        .iter()
        .position(|candidate| *candidate == kind)
        .unwrap_or(0)
}

fn inbox_owner_key(scope: &ExceptionScope) -> Option<InboxOwnerKey> {
    Some(InboxOwnerKey {
        source_id: scope.source_id.as_str().to_owned(),
        session_id: scope.session_id.clone()?,
        worker_id: scope.worker_id.clone(),
    })
}

fn section_for(
    item: &InboxItem,
    entry: Option<&DecisionHomeCandidate>,
    copy: &DecisionCopy,
) -> Option<DecisionSectionKind> {
    match item.category {
        ExceptionCategory::NeedsResponse => Some(DecisionSectionKind::NeedsResponse),
        ExceptionCategory::Working => Some(DecisionSectionKind::Working),
        ExceptionCategory::ReadyForReview => {
            if is_recently_finished(item, entry, copy) {
                Some(DecisionSectionKind::RecentlyFinished)
            } else {
                Some(DecisionSectionKind::ReadyForReview)
            }
        }
        ExceptionCategory::CollectionAttention => None,
    }
}

fn is_recently_finished(
    item: &InboxItem,
    entry: Option<&DecisionHomeCandidate>,
    copy: &DecisionCopy,
) -> bool {
    if item.kind != ExceptionKind::AgentCompleted {
        return false;
    }
    if let Some(entry) = entry {
        if let Some(verdict) = entry.facts.revision_verdict {
            return matches!(verdict, RevisionVerdict::PassedForRecordedRevision);
        }
        if let Some(result) = entry.facts.check_result {
            return matches!(result, CheckResult::Passed);
        }
        if let ExceptionDetail::Completed { verification, .. } = &entry.candidate.detail {
            return matches!(verification, VerificationStatus::Passed);
        }
        return false;
    }
    matches!(
        copy.status,
        "Check passed" | "Check passed for recorded revision"
    )
}

fn copy_for_item(
    input: &DecisionHomeInput,
    item: &InboxItem,
    entry: &DecisionHomeCandidate,
) -> DecisionCopy {
    let facts = &entry.facts;
    let mut decision = DecisionInput::new(&entry.candidate)
        .with_route(item.native_return.clone())
        .with_evidence_pending(input.refresh_pending)
        .with_truncated_history(
            input.history_truncated || item.evidence_truncated || facts.history_truncated,
        );
    if let Some(verdict) = facts.revision_verdict {
        decision = decision.with_revision(verdict);
    }
    if let Some(result) = facts.check_result {
        decision = decision.with_check_result(result);
    }
    if let Some(state) = facts.capture_state {
        decision = decision.with_capture_state(state);
    }
    if !facts.capture_reasons.is_empty() {
        decision = decision.with_capture_reasons(&facts.capture_reasons);
    }
    if let Some(basis) = facts.evidence_basis {
        decision = decision.with_evidence_basis(basis);
    }
    if let Some(evidence) = facts.change_evidence {
        decision = decision.with_change_evidence(evidence);
    }
    DecisionCopy::from_input(&decision)
}

/// Fallback only for ordinary model rows whose exact candidate record was not
/// supplied by the page. It keeps the existing safe model reason/action and
/// never invents verification or payload content.
fn fallback_copy(item: &InboxItem) -> DecisionCopy {
    let status = match item.kind {
        ExceptionKind::PendingRequest => "Needs your response",
        ExceptionKind::AgentRunning => "Working",
        ExceptionKind::AgentCompleted => "Completed",
        ExceptionKind::AgentCompletedWithStaleCheck => "Review needed",
        ExceptionKind::AgentFailed => "Failed",
        ExceptionKind::AgentInterrupted => "Interrupted",
        ExceptionKind::RecordedCheckFailed => "Check failed",
        ExceptionKind::RecordedToolFailed => "Tool failed",
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => {
            "Coverage attention"
        }
    };
    DecisionCopy {
        status,
        reason: if item.reason.trim().is_empty() {
            "No reason recorded.".into()
        } else {
            item.reason.clone()
        },
        availability: "Recorded evidence only; no additional evidence is implied.".into(),
        next_step: item.action.label.clone(),
        edit: None,
        details: Vec::new(),
    }
}

fn lifecycle_label(kind: ExceptionKind) -> &'static str {
    match kind {
        ExceptionKind::PendingRequest => "Pending request",
        ExceptionKind::AgentRunning => "Running",
        ExceptionKind::AgentCompleted | ExceptionKind::AgentCompletedWithStaleCheck => "Completed",
        ExceptionKind::AgentFailed => "Failed",
        ExceptionKind::AgentInterrupted => "Interrupted",
        ExceptionKind::RecordedCheckFailed | ExceptionKind::RecordedToolFailed => {
            "Recorded failure"
        }
        ExceptionKind::IncompleteSummaryCoverage | ExceptionKind::IncompleteCaptureCoverage => {
            "Coverage attention"
        }
    }
}

fn verification_label(kind: ExceptionKind, copy: &DecisionCopy) -> Option<String> {
    matches!(
        kind,
        ExceptionKind::AgentCompleted
            | ExceptionKind::AgentCompletedWithStaleCheck
            | ExceptionKind::RecordedCheckFailed
    )
    .then(|| copy.status.to_owned())
}

fn coverage_text(copy: &DecisionCopy, item: &InboxItem, queue: &InboxQueue) -> String {
    let mut coverage = copy.availability.trim().to_owned();
    if coverage.is_empty() {
        coverage.push_str("Recorded evidence only.");
    }
    if queue.coverage().is_partial() && !coverage.to_ascii_lowercase().contains("history") {
        coverage.push_str(" History page is bounded.");
    }
    if item.evidence_truncated
        && !coverage
            .to_ascii_lowercase()
            .contains("evidence references")
    {
        coverage.push_str(" Evidence references are bounded.");
    }
    coverage
}

struct RowOwnerFields {
    task: String,
    project: Option<String>,
    runtime: String,
    worker: Option<String>,
}

fn resolve_owner_fields(
    input: &DecisionHomeInput,
    item: &InboxItem,
    owner_key: &InboxOwnerKey,
) -> RowOwnerFields {
    if let Some(owner) = input.owners.get(owner_key) {
        let task = owner
            .task
            .as_deref()
            .map(str::trim)
            .filter(|task| !task.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| item.task.clone());
        let worker = owner
            .worker_name
            .clone()
            .or_else(|| item.scope.worker_id.as_ref().map(|_| "Worker".to_owned()));
        return RowOwnerFields {
            task,
            project: owner.project.clone(),
            runtime: owner.runtime.clone(),
            worker,
        };
    }
    let (project, runtime, worker) = parse_owner_line(&item.owner, item.scope.worker_id.is_some());
    RowOwnerFields {
        task: item.task.clone(),
        project,
        runtime,
        worker,
    }
}

/// Parse the existing inbox model's resolved `project · runtime [· worker]`
/// owner line back into B1's display fields. Safe labels are re-sanitized by
/// the layout; this never constructs identity from labels.
fn parse_owner_line(line: &str, worker_scope: bool) -> (Option<String>, String, Option<String>) {
    let parts: Vec<&str> = line
        .split(" · ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return (None, String::new(), None);
    }
    if worker_scope {
        return match parts.as_slice() {
            [runtime] => (None, (*runtime).to_owned(), None),
            [runtime, worker] => (None, (*runtime).to_owned(), Some((*worker).to_owned())),
            [project, runtime, rest @ ..] => (
                Some((*project).to_owned()),
                (*runtime).to_owned(),
                Some(rest.join(" · ")),
            ),
            [] => (None, String::new(), None),
        };
    }
    match parts.as_slice() {
        [runtime] => (None, (*runtime).to_owned(), None),
        [project, rest @ ..] => (Some((*project).to_owned()), rest.join(" · "), None),
        [] => (None, String::new(), None),
    }
}

fn safe_source_label(raw: &str, queue: &InboxQueue) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let visible = crate::visible_text(&collapsed);
    let mut label = visible.trim().to_owned();
    if label.is_empty() {
        return String::new();
    }
    for item in queue.items() {
        let scope = &item.scope;
        for token in [
            Some(scope.source_id.as_str()),
            scope.session_id.as_deref(),
            scope.worker_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if token.chars().count() >= 4 {
                label = label.replace(token, "…");
            }
        }
    }
    let trimmed = label.trim();
    if trimmed.is_empty()
        || trimmed == "…"
        || crate::display_title::uuid(trimmed.as_bytes())
        || (matches!(trimmed.len(), 32 | 64)
            && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()))
        || trimmed.contains(['/', '\\'])
        || trimmed.starts_with("harness.")
        || trimmed.starts_with("otlp.")
    {
        return String::new();
    }
    crate::theme::clip_cells(trimmed, 32)
}

fn compose_message_line(
    refresh_pending: bool,
    pending_changes: bool,
    count_scope: &str,
    notice: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if refresh_pending {
        parts.push("Refresh pending".into());
    }
    if pending_changes {
        parts.push("New items · R refresh".into());
    }
    if !count_scope.is_empty() {
        parts.push(count_scope.to_owned());
    }
    if let Some(notice) = notice.map(str::trim).filter(|notice| !notice.is_empty()) {
        parts.push(notice.to_owned());
    }
    parts.join(" · ")
}

fn compose_empty_message(
    presentation: InboxPresentation,
    queue: &InboxQueue,
    filter: InboxFilter,
    visible_ids: &[ExceptionCandidateId],
) -> String {
    if !visible_ids.is_empty()
        && visible_ids.iter().all(|id| {
            queue
                .item(id)
                .is_some_and(|item| item.category == ExceptionCategory::CollectionAttention)
        })
    {
        return format!(
            "Capture attention · {} items · existing review view · 0 show all runs",
            visible_ids.len()
        );
    }
    if matches!(presentation, InboxPresentation::FilterEmpty)
        && filter == InboxFilter::All
        && queue.counts().collection_attention > 0
        && queue.counts().total() == 0
    {
        return format!(
            "Capture attention · {} items · existing review view · 0 show all runs",
            queue.counts().collection_attention
        );
    }
    let copy = DecisionCopy::for_presentation(presentation);
    format!("{} · {}", copy.status, copy.next_step)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::evidence_contracts::CaptureCoverage;
    use agenturm_kernel::exception_candidates::reduce_exception_candidates;
    use agenturm_kernel::native_review::NativeRequestKind;
    use agenturm_kernel::work_summary::{
        CheckFact, CoverageState, EvidenceCoverage, FactRef, OutcomeState, OutcomeSummary,
        PendingRequestReason, PendingRequestSummary, SourceSessionKey, SourceSessionSummary,
        SummaryValue, TurnWorkerKey, VerificationSummary, WorkSummary, WorkSummaryScope,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const BASE_NS: u64 = 1_798_621_200_000_000_000;
    const SECOND_NS: u64 = 1_000_000_000;
    const PRIVATE_SESSION: &str = "private-session-canary";
    const PRIVATE_WORKER: &str = "private-worker-canary";

    fn at(seconds: u64) -> u64 {
        BASE_NS + seconds * SECOND_NS
    }

    fn source_id(value: &str) -> ExtensionId {
        ExtensionId::parse(value).expect("valid synthetic source id")
    }

    fn scope(session: &str, worker: Option<&str>, turn: Option<&str>) -> ExceptionScope {
        ExceptionScope {
            source_id: source_id("harness.fixture"),
            session_id: Some(session.to_owned()),
            worker_id: worker.map(str::to_owned),
            turn_id: turn.map(str::to_owned),
        }
    }

    fn fact(scope: &ExceptionScope, event: &str, observed: u64) -> FactRef {
        FactRef {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            worker_id: scope.worker_id.clone(),
            turn_id: scope.turn_id.clone(),
            operation_id: None,
            event_id: event.to_owned(),
            revision: 0,
            observed_at_unix_ns: Some(observed),
            snapshot_id: Some(7.into()),
        }
    }

    fn base_summary(scope: &ExceptionScope, observed: u64) -> WorkSummary {
        WorkSummary {
            contract_version: 1,
            scope: WorkSummaryScope {
                source_session: SourceSessionKey {
                    source_id: scope.source_id.clone(),
                    session_id: scope.session_id.clone().unwrap_or_default(),
                },
                turn_worker: Some(TurnWorkerKey {
                    worker_id: scope.worker_id.clone(),
                    turn_id: scope.turn_id.clone(),
                }),
                snapshot_id: Some(7.into()),
            },
            task: SummaryValue::Unknown,
            source_session: SourceSessionSummary {
                recorded_state: SummaryValue::Unknown,
                relationship: SummaryValue::Unknown,
                updated_at_unix_ns: Some(observed),
            },
            turn_worker: SummaryValue::Unknown,
            latest_action: SummaryValue::Unknown,
            pending_request: SummaryValue::Unknown,
            reported_changes: SummaryValue::Unknown,
            verification: SummaryValue::Unknown,
            outcome: SummaryValue::Unknown,
            usage: SummaryValue::Unknown,
            evidence_refs: Vec::new(),
            evidence_coverage: EvidenceCoverage {
                state: CoverageState::Complete,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: Some(1),
                receipt_sequence: Some(1),
                snapshot_id: Some(7.into()),
                reasons: Vec::new(),
            },
        }
    }

    fn failed_check_summary(scope: &ExceptionScope, event: &str, observed: u64) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.verification = SummaryValue::Known(VerificationSummary {
            status: VerificationStatus::Failed,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(1),
            checks: vec![CheckFact {
                category: "test".to_owned(),
                result: CheckResult::Failed,
                fact: fact(scope, event, observed),
            }],
            checks_truncated: false,
        });
        summary
    }

    fn running_summary(scope: &ExceptionScope, event: &str, observed: u64) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.outcome = SummaryValue::Known(OutcomeSummary {
            state: OutcomeState::Running,
            reason_code: None,
            fact: fact(scope, event, observed),
        });
        summary
    }

    fn pending_summary(
        scope: &ExceptionScope,
        event: &str,
        observed: u64,
        seen: bool,
    ) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.pending_request = SummaryValue::Known(PendingRequestSummary {
            kind: Some(NativeRequestKind::Approval),
            reason: PendingRequestReason::Approval,
            seen: Some(seen),
            fact: fact(scope, event, observed),
        });
        summary
    }

    fn completed_summary(
        scope: &ExceptionScope,
        event: &str,
        observed: u64,
        verification: VerificationStatus,
    ) -> WorkSummary {
        let mut summary = base_summary(scope, observed);
        summary.outcome = SummaryValue::Known(OutcomeSummary {
            state: OutcomeState::Completed,
            reason_code: None,
            fact: fact(scope, event, observed),
        });
        summary.verification = SummaryValue::Known(VerificationSummary {
            status: verification,
            checks_total: SummaryValue::Known(1),
            failed_checks: SummaryValue::Known(if verification == VerificationStatus::Failed {
                1
            } else {
                0
            }),
            checks: vec![CheckFact {
                category: "test".to_owned(),
                result: match verification {
                    VerificationStatus::Passed => CheckResult::Passed,
                    VerificationStatus::Failed => CheckResult::Failed,
                    _ => CheckResult::Unknown,
                },
                fact: fact(scope, event, observed),
            }],
            checks_truncated: false,
        });
        summary
    }

    fn partial_capture(scope: &ExceptionScope) -> CaptureCoverage {
        CaptureCoverage {
            scope: agenturm_kernel::evidence_contracts::CaptureScope {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone(),
                worker_id: scope.worker_id.clone(),
                turn_id: scope.turn_id.clone(),
                snapshot_id: Some(7.into()),
            },
            state: CaptureState::Partial,
            evidence: EvidenceCoverage {
                state: CoverageState::Partial,
                page_truncated: false,
                collection_truncated: false,
                retained_observations: None,
                receipt_sequence: None,
                snapshot_id: Some(7.into()),
                reasons: Vec::new(),
            },
            classes: Vec::new(),
            classes_truncated: false,
            reasons: vec![CaptureReason::PageLimited],
        }
    }

    fn input_for(
        summaries: &[WorkSummary],
        captures: &[CaptureCoverage],
        catalog: &InboxCatalog,
        routes: &InboxRouteLookup,
        page_truncated: bool,
    ) -> DecisionHomeInput {
        let reduction = reduce_exception_candidates(summaries, captures, page_truncated);
        DecisionHomeInput::from_reduction(&reduction, catalog, routes, InboxAvailability::Ready)
    }

    fn render(presenter: &mut DecisionHomePresenter, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| presenter.draw(frame)).unwrap();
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
    fn verification_gap_is_visible_without_opening_a_log() {
        let scope = scope("session-gap", None, Some("turn-gap"));
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-gap",
            None,
            InboxOwner::new("Checkout review", Some("billing"), "Codex", None),
        );
        let summaries = vec![completed_summary(
            &scope,
            "outcome-gap",
            at(10),
            VerificationStatus::Unknown,
        )];
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        let input = DecisionHomeInput::from_reduction(
            &reduction,
            &catalog,
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        )
        .with_source_label("Saved history");
        let mut presenter = DecisionHomePresenter::new(input);
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(
            flat_text.contains("no check result is recorded"),
            "verification gap reason missing at 80x24:\n{text}"
        );
        assert!(
            flat_text.contains("Enter Review the work"),
            "advertised action missing at 80x24:\n{text}"
        );
        assert!(
            flat_text.contains("Ready for review"),
            "section heading missing:\n{text}"
        );
        let wide = render(&mut presenter, 120, 30);
        let flat_wide = flat(&wide);
        assert!(flat_wide.contains("Selected task"), "{wide}");
        assert!(flat_wide.contains("Check not recorded"), "{wide}");
        assert!(flat_wide.contains("Lifecycle Completed"), "{wide}");
        assert!(
            flat_wide.contains("Verification Check not recorded"),
            "{wide}"
        );
        assert!(
            flat_wide.contains("Saved evidence records completion"),
            "{wide}"
        );
    }

    #[test]
    fn stale_check_and_revision_facts_stay_cautious() {
        let scope = scope("session-stale", None, Some("turn-stale"));
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-stale",
            None,
            InboxOwner::new("Checkout review", Some("billing"), "Codex", None),
        );
        let summaries = vec![completed_summary(
            &scope,
            "outcome-stale",
            at(20),
            VerificationStatus::Unknown,
        )];
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        let candidate = reduction.candidates[0].clone();
        let input = DecisionHomeInput::from_reduction(
            &reduction,
            &catalog,
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        )
        .with_candidate_facts(
            candidate.clone(),
            DecisionHomeFacts::new()
                .with_revision(RevisionVerdict::PassedBeforeLaterChange)
                .with_change_evidence(ChangeEvidence::ReportedEdit),
        );
        let mut presenter = DecisionHomePresenter::new(input);
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(
            flat_text.contains("passed before a later reported edit"),
            "{text}"
        );
        let wide = render(&mut presenter, 120, 30);
        let flat_wide = flat(&wide);
        assert!(flat_wide.contains("Review needed"), "{wide}");
        assert!(flat_wide.contains("Verification Review needed"), "{wide}");
        assert!(
            flat_wide.contains("timing alone does not confirm"),
            "{wide}"
        );
        let row = presenter.selected_row().expect("selected row");
        assert_eq!(row.copy.status, "Review needed");
        assert!(
            row.copy
                .availability
                .contains("timing alone does not confirm")
        );
        assert!(row.copy.edit.is_some());
    }

    #[test]
    fn same_title_tasks_are_distinguishable_at_eighty_columns() {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-alpha",
            Some(PRIVATE_WORKER),
            InboxOwner::new(
                "Checkout review",
                Some("/private/team/billing"),
                "Codex",
                Some("Reviewer Blue"),
            ),
        );
        catalog.insert_owner(
            "harness.fixture",
            "session-beta",
            None,
            InboxOwner::new("Checkout review", Some("web"), "Claude Code", None),
        );
        let worker_scope = scope("session-alpha", Some(PRIVATE_WORKER), Some("turn-alpha"));
        let main_scope = scope("session-beta", None, Some("turn-beta"));
        let summaries = vec![
            failed_check_summary(&worker_scope, "check-alpha", at(20)),
            failed_check_summary(&main_scope, "check-beta", at(10)),
        ];
        let mut input = input_for(
            &summaries,
            &[],
            &catalog,
            &InboxRouteLookup::default(),
            false,
        )
        .with_source_label("Saved history");
        input.owners.insert(
            InboxOwnerKey::new("harness.fixture", "session-alpha", Some(PRIVATE_WORKER)),
            InboxOwner::new(
                "Checkout review",
                Some("billing"),
                "Codex",
                Some("Reviewer Blue"),
            ),
        );
        let mut presenter = DecisionHomePresenter::new(input);
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("billing"), "{text}");
        assert!(flat_text.contains("web"), "{text}");
        assert!(flat_text.contains("Claude Code"), "{text}");
        assert!(flat_text.contains("Reviewer Blue"), "{text}");
        let lines: Vec<&str> = text.lines().collect();
        let task_lines: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|line| line.contains("Checkout review"))
            .collect();
        assert_eq!(task_lines.len(), 2, "{text}");
        assert_ne!(task_lines[0].trim(), task_lines[1].trim(), "{text}");
        for secret in [
            PRIVATE_WORKER,
            PRIVATE_SESSION,
            "session-alpha",
            "/private/team/billing",
        ] {
            assert!(!text.contains(secret), "leaked {secret}:\n{text}");
        }
    }

    #[test]
    fn enter_emits_the_advertised_typed_action_and_esc_preserves_history() {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-wait",
            None,
            InboxOwner::new("Approve billing change", Some("billing"), "Codex", None),
        );
        catalog.insert_owner(
            "harness.fixture",
            "session-fail",
            None,
            InboxOwner::new("Fix checkout test", Some("web"), "Codex", None),
        );
        let wait_scope = scope("session-wait", None, Some("turn-wait"));
        let fail_scope = scope("session-fail", None, Some("turn-fail"));
        let summaries = vec![
            pending_summary(&wait_scope, "request-wait", at(20), true),
            failed_check_summary(&fail_scope, "check-fail", at(10)),
        ];
        let mut routes = InboxRouteLookup::default();
        routes.insert(
            "harness.fixture",
            "session-wait",
            None,
            super::super::InboxNativeReturn::VerifiedLiveTarget,
        );
        let input = input_for(&summaries, &[], &catalog, &routes, false);
        let mut presenter = DecisionHomePresenter::new(input);
        presenter.set_exit_route(DecisionExitRoute::History);
        presenter.set_exit_owner(Some(DecisionOwnerKey::from_scope(&fail_scope)));
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("Enter Return to the agent"), "{text}");

        let event = presenter.handle_key(KeyCode::Enter);
        let InboxEvent::Activate(request) = event else {
            panic!("Enter must emit Activate, got different event");
        };
        assert_eq!(request.action.label, "Return to the agent");
        assert_eq!(
            request.action.kind,
            super::super::InboxActionKind::VerifiedNativeReturn
        );
        assert_eq!(request.scope, wait_scope);
        assert_eq!(
            request.action.label,
            presenter.selected_row().unwrap().action.label
        );

        assert_eq!(presenter.handle_key(KeyCode::Down), InboxEvent::None);
        let text = render(&mut presenter, 80, 24);
        assert!(flat(&text).contains("Enter Recorded failures"), "{text}");
        let event = presenter.handle_key(KeyCode::Enter);
        let InboxEvent::Activate(request) = event else {
            panic!("Enter must emit the next advertised action");
        };
        assert_eq!(request.action.label, "Recorded failures");
        assert_eq!(
            request.action.kind,
            super::super::InboxActionKind::InspectRecordedFailure
        );
        assert_eq!(request.scope, fail_scope);

        let exit = presenter.handle_key(KeyCode::Esc);
        assert_eq!(exit, InboxEvent::Exit);
        let exit = presenter.exit_request();
        assert_eq!(exit.route, DecisionExitRoute::History);
        assert_eq!(exit.owner, Some(DecisionOwnerKey::from_scope(&fail_scope)));
        assert_eq!(exit.place.selected, Some(request.candidate_id));
        assert_eq!(exit.place.filter, InboxFilter::All);
    }

    #[test]
    fn no_exception_flow_keeps_explicit_empty_copy_and_exit() {
        let reduction = reduce_exception_candidates(&[], &[], false);
        let input = DecisionHomeInput::from_reduction(
            &reduction,
            &InboxCatalog::default(),
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        )
        .with_source_label("Saved history");
        let mut presenter = DecisionHomePresenter::new(input);
        presenter.set_exit_route(DecisionExitRoute::Agents);
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("No runs need review"), "{text}");
        assert!(flat_text.contains("Go back to Agents"), "{text}");
        assert!(flat_text.contains("All 0 runs"), "{text}");
        assert_eq!(presenter.handle_key(KeyCode::Enter), InboxEvent::None);
        assert_eq!(presenter.handle_key(KeyCode::Esc), InboxEvent::Exit);
        assert_eq!(presenter.exit_request().route, DecisionExitRoute::Agents);

        let loading = DecisionHomeInput::new(
            InboxQueue::build(
                &reduction,
                &InboxCatalog::default(),
                &InboxRouteLookup::default(),
            ),
            InboxAvailability::Loading,
        );
        let mut loading_presenter = DecisionHomePresenter::new(loading);
        let loading_text = render(&mut loading_presenter, 80, 24);
        assert!(flat(&loading_text).contains("Loading"), "{loading_text}");
        assert!(
            flat(&loading_text).contains("Wait for loading to finish"),
            "{loading_text}"
        );

        let denied = DecisionHomeInput::new(
            InboxQueue::build(
                &reduction,
                &InboxCatalog::default(),
                &InboxRouteLookup::default(),
            ),
            InboxAvailability::Unauthorized {
                reason: super::super::InboxUnauthorizedReason::PermissionDenied,
            },
        );
        let mut denied_presenter = DecisionHomePresenter::new(denied);
        let denied_text = render(&mut denied_presenter, 80, 24);
        assert!(
            flat(&denied_text).contains("Permission denied"),
            "{denied_text}"
        );
        assert!(
            flat(&denied_text).contains("existing grant controls"),
            "{denied_text}"
        );
    }

    #[test]
    fn empty_groups_are_hidden_and_refresh_scope_stays_visible() {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-work",
            None,
            InboxOwner::new("Repair retry handling", Some("agenturm"), "Codex", None),
        );
        catalog.insert_owner(
            "harness.fixture",
            "session-review",
            None,
            InboxOwner::new("Update packaging checks", Some("cli"), "Codex", None),
        );
        let work_scope = scope("session-work", None, Some("turn-work"));
        let review_scope = scope("session-review", None, Some("turn-review"));
        let summaries = vec![
            running_summary(&work_scope, "run-work", at(20)),
            completed_summary(
                &review_scope,
                "outcome-review",
                at(10),
                VerificationStatus::Passed,
            ),
        ];
        let mut input = input_for(
            &summaries,
            &[],
            &catalog,
            &InboxRouteLookup::default(),
            false,
        )
        .with_source_label("Saved history");
        let mut presenter = DecisionHomePresenter::new(input.clone());
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("Working"), "{text}");
        assert!(flat_text.contains("Recently finished"), "{text}");
        assert!(!text.contains("Needs a response"), "{text}");
        assert!(!text.contains("Ready for review"), "{text}");
        assert!(flat_text.contains("All 2 runs"), "{text}");

        // The layout's preferred section order is Working then Recently
        // finished, while B3's canonical queue order prefers ReadyForReview
        // first. Selection movement follows the rendered order and Enter still
        // emits exactly the advertised row action.
        let visual_ids: Vec<ExceptionCandidateId> = presenter
            .view()
            .rows()
            .iter()
            .map(|row| row.candidate_id.clone())
            .collect();
        assert_eq!(visual_ids.len(), 2);
        assert_eq!(presenter.view().selected_index(), Some(1));
        assert_eq!(presenter.handle_key(KeyCode::Down), InboxEvent::None);
        assert_eq!(presenter.view().selected_index(), Some(0));
        let selected = presenter.selected_row().expect("selected row").clone();
        let InboxEvent::Activate(request) = presenter.handle_key(KeyCode::Enter) else {
            panic!("Enter must emit the visual selection's action");
        };
        assert_eq!(request.candidate_id, selected.candidate_id);
        assert_eq!(request.action.label, selected.action.label);
        assert_eq!(request.scope, selected.scope);
        assert_eq!(selected.scope, work_scope);

        // A new candidate arrives; B3 keeps the frozen order and selection while
        // the presenter shows pending refresh and updated counts.
        catalog.insert_owner(
            "harness.fixture",
            "session-new",
            None,
            InboxOwner::new("New wait", Some("cli"), "Codex", None),
        );
        let new_scope = scope("session-new", None, Some("turn-new"));
        let mut fresh_summaries = summaries.clone();
        fresh_summaries.push(pending_summary(&new_scope, "request-new", at(30), false));
        let fresh_input = input_for(
            &fresh_summaries,
            &[],
            &catalog,
            &InboxRouteLookup::default(),
            false,
        );
        let selected_before = presenter.navigation().selected_id().cloned();
        presenter.update(fresh_input);
        assert_eq!(
            presenter.navigation().selected_id(),
            selected_before.as_ref()
        );
        assert!(presenter.view().pending_refresh());
        assert!(presenter.navigation().has_pending_changes());
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("New items · R refresh"), "{text}");
        assert!(
            flat_text.contains("All 3 runs"),
            "count scope must reflect the refreshed queue:\n{text}"
        );
        assert!(presenter.apply_pending_order());
        assert!(!presenter.view().pending_refresh());
        let text = render(&mut presenter, 80, 24);
        assert!(!text.contains("New items"), "{text}");
        assert!(flat(&text).contains("Needs a response"), "{text}");

        input.refresh_pending = true;
        let mut refresh_presenter = DecisionHomePresenter::new(input);
        let text = render(&mut refresh_presenter, 110, 30);
        assert!(flat(&text).contains("Refresh pending"), "{text}");

        // Filtering to a category that is empty yields the B2 filter-empty copy.
        let mut filtered = DecisionHomePresenter::new(input_for(
            &summaries,
            &[],
            &catalog,
            &InboxRouteLookup::default(),
            false,
        ));
        assert_eq!(filtered.handle_key(KeyCode::Char('1')), InboxEvent::None);
        let text = render(&mut filtered, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("No runs in this filter"), "{text}");
        assert!(flat_text.contains("Press 0 to show all runs"), "{text}");
        assert!(!text.contains("Working"), "{text}");
    }

    #[test]
    fn existing_opt_in_state_migrates_without_losing_place() {
        let scope = scope("session-opt-in", None, Some("turn-opt-in"));
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-opt-in",
            None,
            InboxOwner::new("Legacy inbox row", Some("billing"), "Codex", None),
        );
        let summaries = vec![failed_check_summary(&scope, "check-opt-in", at(10))];
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        let state = InboxState::from_reduction(
            &reduction,
            &catalog,
            &InboxRouteLookup::default(),
            InboxAvailability::Ready,
        );
        let mut presenter = DecisionHomePresenter::from_inbox_state(&state, &reduction.candidates);
        assert_eq!(presenter.view().len(), 1);
        let text = render(&mut presenter, 80, 24);
        assert!(flat(&text).contains("Legacy inbox row"), "{text}");
        assert!(flat(&text).contains("recorded test check failed"), "{text}");
        assert!(flat(&text).contains("Enter Recorded failures"), "{text}");
        assert_eq!(
            presenter.selected_copy().expect("selected copy").status,
            "Check failed"
        );
        // The existing opt-in renderer remains available for comparison.
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| super::super::draw(frame, &state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let opt_in_text = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(opt_in_text.contains("Agenturm · Review"), "{opt_in_text}");
        assert!(opt_in_text.contains("Legacy inbox row"), "{opt_in_text}");
    }

    #[test]
    fn collection_coverage_is_scoped_explicitly_and_not_a_decision_row() {
        let scope = scope("session-partial", None, Some("turn-partial"));
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Codex");
        catalog.insert_owner(
            "harness.fixture",
            "session-partial",
            None,
            InboxOwner::new("Partial run", Some("billing"), "Codex", None),
        );
        let summaries = vec![running_summary(&scope, "run-partial", at(10))];
        let input = input_for(
            &summaries,
            &[partial_capture(&scope)],
            &catalog,
            &InboxRouteLookup::default(),
            false,
        );
        let mut presenter = DecisionHomePresenter::new(input);
        let text = render(&mut presenter, 120, 30);
        let flat_text = flat(&text);
        assert!(!flat_text.contains("Capture attention 1"), "{text}");
        assert!(flat_text.contains("Partial history"), "{text}");
        assert_eq!(presenter.handle_key(KeyCode::Char('4')), InboxEvent::None);
        let text = render(&mut presenter, 80, 24);
        let flat_text = flat(&text);
        assert!(flat_text.contains("Capture attention · 1 items"), "{text}");
        assert!(flat_text.contains("0 show all runs"), "{text}");
        assert_eq!(presenter.handle_key(KeyCode::Char('0')), InboxEvent::None);
        let text = render(&mut presenter, 80, 24);
        assert!(flat(&text).contains("Working"), "{text}");
    }
}
