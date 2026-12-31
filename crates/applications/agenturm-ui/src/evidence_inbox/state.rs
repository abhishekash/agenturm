//! Interaction state for the evidence inbox: frozen ordering while
//! navigating, exact-ID selection, explicit pending reorder, late-response
//! rejection and origin restoration for Back.

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::exception_candidates::{
    ExceptionCandidateId, ExceptionCategory, ExceptionReduction, ExceptionScope,
};
use crossterm::event::KeyCode;

use super::model::{
    InboxAction, InboxCatalog, InboxItem, InboxNativeReturn, InboxQueue, InboxRouteLookup,
};
use super::render;
use super::{InboxAvailability, InboxPresentation, InboxUnauthorizedReason};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InboxView {
    #[default]
    Queue,
    Inspector,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InboxFilter {
    #[default]
    All,
    NeedsResponse,
    ReadyForReview,
    Working,
    CollectionAttention,
}

impl InboxFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::NeedsResponse => "Needs you",
            Self::ReadyForReview => "Review",
            Self::Working => "Working",
            Self::CollectionAttention => "Capture",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::NeedsResponse,
            Self::NeedsResponse => Self::ReadyForReview,
            Self::ReadyForReview => Self::Working,
            Self::Working => Self::CollectionAttention,
            Self::CollectionAttention => Self::All,
        }
    }

    pub fn category(self) -> Option<ExceptionCategory> {
        match self {
            Self::All => None,
            Self::NeedsResponse => Some(ExceptionCategory::NeedsResponse),
            Self::ReadyForReview => Some(ExceptionCategory::ReadyForReview),
            Self::Working => Some(ExceptionCategory::Working),
            Self::CollectionAttention => Some(ExceptionCategory::CollectionAttention),
        }
    }

    fn matches(self, category: ExceptionCategory) -> bool {
        match self.category() {
            Some(filter) => filter == category,
            // Capture checks are a separate filter, never primary run rows.
            None => !matches!(category, ExceptionCategory::CollectionAttention),
        }
    }
}

/// Result of routing one key press. `Activate` describes an explicit action
/// destination and never executes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InboxEvent {
    None,
    Exit,
    Back,
    OpenInspector,
    Activate(Box<InboxActionRequest>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxActionRequest {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub action: InboxAction,
    pub snapshot_id: Option<ReadSnapshot>,
    pub selection_generation: u64,
}

/// Origin captured before opening the inspector or an action route.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxOrigin {
    pub selected: Option<ExceptionCandidateId>,
    pub filter: InboxFilter,
    pub scroll: usize,
    pub show_references: bool,
    pub order: Vec<ExceptionCandidateId>,
    pub snapshot_id: Option<ReadSnapshot>,
}

/// Request token for a detail async read. A response is accepted only for the
/// same selection generation, exact candidate ID, exact owner scope and
/// snapshot; a late response for A can never appear under B.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxDetailRequest {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub snapshot_id: Option<ReadSnapshot>,
    pub selection_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxDetailResponse {
    pub candidate_id: ExceptionCandidateId,
    pub scope: ExceptionScope,
    pub snapshot_id: Option<ReadSnapshot>,
    pub native_return: Option<InboxNativeReturn>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxStaleRejection {
    ChangedGeneration,
    DifferentOwner,
    ChangedSnapshot,
}

impl InboxStaleRejection {
    pub fn message(self) -> &'static str {
        match self {
            Self::ChangedGeneration => {
                "Late response for another run ignored; selection unchanged."
            }
            Self::DifferentOwner => "Response for a different owner ignored; selection unchanged.",
            Self::ChangedSnapshot => "Response for an older snapshot ignored; selection unchanged.",
        }
    }
}

/// Inbox state machine. The queue is always built from one bounded reduction;
/// ordering stays frozen while the operator navigates until the pending order
/// is explicitly applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxState {
    queue: InboxQueue,
    availability: InboxAvailability,
    view: InboxView,
    filter: InboxFilter,
    selected: Option<ExceptionCandidateId>,
    show_references: bool,
    frozen_order: Vec<ExceptionCandidateId>,
    pending_order: Option<Vec<ExceptionCandidateId>>,
    scroll: usize,
    detail_scroll: usize,
    origin: Option<InboxOrigin>,
    selection_generation: u64,
    revision_generation: u64,
    notice: Option<String>,
    viewport_width: u16,
    viewport_height: u16,
}

impl InboxState {
    pub fn new(queue: InboxQueue, availability: InboxAvailability) -> Self {
        let order = queue.order().to_vec();
        let mut state = Self {
            queue,
            availability,
            view: InboxView::Queue,
            filter: InboxFilter::All,
            selected: None,
            show_references: false,
            frozen_order: order,
            pending_order: None,
            scroll: 0,
            detail_scroll: 0,
            origin: None,
            selection_generation: 0,
            revision_generation: 0,
            notice: None,
            viewport_width: 0,
            viewport_height: 0,
        };
        let first = state.visible_ids().into_iter().next();
        state.selected = first;
        state
    }

    pub fn from_reduction(
        reduction: &ExceptionReduction,
        catalog: &InboxCatalog,
        routes: &InboxRouteLookup,
        availability: InboxAvailability,
    ) -> Self {
        Self::new(InboxQueue::build(reduction, catalog, routes), availability)
    }

    pub fn view(&self) -> InboxView {
        self.view
    }

    pub fn filter(&self) -> InboxFilter {
        self.filter
    }

    pub fn selected_id(&self) -> Option<&ExceptionCandidateId> {
        self.selected.as_ref()
    }

    pub fn selected_item(&self) -> Option<&InboxItem> {
        self.selected.as_ref().and_then(|id| self.queue.item(id))
    }

    pub fn queue(&self) -> &InboxQueue {
        &self.queue
    }

    pub fn availability(&self) -> &InboxAvailability {
        &self.availability
    }

    pub fn frozen_order(&self) -> &[ExceptionCandidateId] {
        &self.frozen_order
    }

    pub fn pending_reorder(&self) -> bool {
        self.pending_order.is_some()
    }

    pub fn pending_order(&self) -> Option<&[ExceptionCandidateId]> {
        self.pending_order.as_deref()
    }

    pub fn show_references(&self) -> bool {
        self.show_references
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn origin(&self) -> Option<&InboxOrigin> {
        self.origin.as_ref()
    }

    pub fn selection_generation(&self) -> u64 {
        self.selection_generation
    }

    pub fn revision_generation(&self) -> u64 {
        self.revision_generation
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn detail_scroll(&self) -> usize {
        self.detail_scroll
    }

    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.viewport_width = width;
        self.viewport_height = height;
        self.ensure_selection_visible();
    }

    /// Visible candidates in frozen order after the active category filter.
    pub fn visible_ids(&self) -> Vec<ExceptionCandidateId> {
        self.frozen_order
            .iter()
            .filter(|id| {
                self.queue
                    .item(id)
                    .is_some_and(|item| self.filter.matches(item.category))
            })
            .cloned()
            .collect()
    }

    pub fn presentation(&self) -> InboxPresentation {
        if matches!(self.availability, InboxAvailability::Loading) && self.queue.is_empty() {
            return InboxPresentation::Loading;
        }
        if let InboxAvailability::Unauthorized { reason } = self.availability {
            return InboxPresentation::Unauthorized { reason };
        }
        let partial =
            self.queue.coverage().is_partial() || self.queue.has_incomplete_candidate_coverage();
        if self.queue.is_empty() {
            return if partial {
                InboxPresentation::Partial
            } else {
                InboxPresentation::Empty
            };
        }
        if self.visible_ids().is_empty() {
            return InboxPresentation::FilterEmpty;
        }
        if partial {
            InboxPresentation::Partial
        } else {
            InboxPresentation::Ready
        }
    }

    /// Notice row only when attention is actionable. Partial coverage is a
    /// compact header status, not a sentence that replaces the queue.
    pub(super) fn notice_line(&self) -> Option<String> {
        let presentation = self.presentation();
        let pending = self.pending_reorder();
        let status = match presentation {
            InboxPresentation::Ready if !pending => None,
            InboxPresentation::Ready => Some("New items · R refresh".into()),
            InboxPresentation::Partial if pending => Some("New items · R refresh".into()),
            InboxPresentation::Partial => None,
            InboxPresentation::FilterEmpty if pending => Some(format!(
                "New items · R refresh · {}",
                presentation.next_action()
            )),
            InboxPresentation::Loading
            | InboxPresentation::Unauthorized { .. }
            | InboxPresentation::Empty
            | InboxPresentation::FilterEmpty => Some(presentation.next_action().into()),
        };
        match (status, self.notice.as_deref()) {
            (Some(status), Some(notice)) => Some(format!("{status} · {notice}")),
            (Some(status), None) => Some(status),
            (None, Some(notice)) => Some(notice.to_owned()),
            (None, None) => None,
        }
    }

    pub(super) fn header_status(&self) -> String {
        let presentation = self.presentation();
        let mut parts = Vec::new();
        if matches!(presentation, InboxPresentation::Partial) {
            parts.push("Partial history".into());
        } else if !matches!(
            presentation,
            InboxPresentation::Ready | InboxPresentation::FilterEmpty
        ) {
            parts.push(presentation.label().to_owned());
        }
        if self.pending_reorder() {
            parts.push("New items".into());
        }
        parts.join(" · ")
    }

    fn queue_capacity_items(&self) -> usize {
        render::queue_capacity_items(
            self.viewport_width,
            self.viewport_height,
            self.notice_line().is_some(),
        )
    }

    fn ensure_selection_visible(&mut self) {
        let visible = self.visible_ids();
        if visible.is_empty() {
            self.scroll = 0;
            return;
        }
        let capacity = self.queue_capacity_items().max(1);
        let selected_index = self
            .selected
            .as_ref()
            .and_then(|selected| visible.iter().position(|id| id == selected));
        let Some(index) = selected_index else {
            self.scroll = self.scroll.min(visible.len().saturating_sub(capacity));
            return;
        };
        if index < self.scroll {
            self.scroll = index;
        }
        if index >= self.scroll.saturating_add(capacity) {
            self.scroll = index + 1 - capacity;
        }
        let max_scroll = visible.len().saturating_sub(capacity);
        self.scroll = self.scroll.min(max_scroll);
    }

    fn set_selected(&mut self, next: Option<ExceptionCandidateId>) -> bool {
        if self.selected == next {
            return false;
        }
        self.selected = next;
        self.selection_generation = self.selection_generation.wrapping_add(1);
        self.detail_scroll = 0;
        self.notice = None;
        self.ensure_selection_visible();
        true
    }

    /// Exact-ID selection among currently visible candidates.
    pub fn select_id(&mut self, id: &ExceptionCandidateId) -> bool {
        let visible = self.visible_ids();
        if !visible.iter().any(|candidate| candidate == id) {
            return false;
        }
        self.set_selected(Some(id.clone()));
        true
    }

    pub fn set_filter(&mut self, filter: InboxFilter) {
        self.filter = filter;
        let visible = self.visible_ids();
        if let Some(selected) = &self.selected
            && visible.iter().any(|candidate| candidate == selected)
        {
            self.ensure_selection_visible();
            return;
        }
        let next = visible.into_iter().next();
        self.set_selected(next);
        if self.selected.is_none() {
            self.scroll = 0;
        }
    }

    pub fn cycle_filter(&mut self) {
        self.set_filter(self.filter.next());
    }

    pub fn toggle_references(&mut self) -> bool {
        self.show_references = !self.show_references;
        self.show_references
    }

    fn select_visible_index(&mut self, index: usize) {
        let visible = self.visible_ids();
        if visible.is_empty() {
            self.set_selected(None);
            return;
        }
        let index = index.min(visible.len() - 1);
        self.set_selected(Some(visible[index].clone()));
    }

    fn move_selection(&mut self, forward: bool) {
        let visible = self.visible_ids();
        if visible.is_empty() {
            self.set_selected(None);
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| visible.iter().position(|id| id == selected));
        let next = match (current, forward) {
            (Some(index), true) => (index + 1) % visible.len(),
            (Some(index), false) => index.checked_sub(1).unwrap_or(visible.len() - 1),
            (None, true) => 0,
            (None, false) => visible.len() - 1,
        };
        self.set_selected(Some(visible[next].clone()));
    }

    pub fn open_inspector(&mut self) -> bool {
        if self.view != InboxView::Queue {
            return false;
        }
        if self.selected_item().is_none() {
            return false;
        }
        let snapshot_id = self.selected_item().and_then(|item| item.snapshot_id);
        self.origin = Some(InboxOrigin {
            selected: self.selected.clone(),
            filter: self.filter,
            scroll: self.scroll,
            show_references: self.show_references,
            order: self.frozen_order.clone(),
            snapshot_id,
        });
        self.view = InboxView::Inspector;
        self.detail_scroll = 0;
        self.notice = None;
        true
    }

    /// Restore the captured origin selection, filter, scroll, reference toggle
    /// and order. If the origin run left the queue, keep the nearest row and
    /// never show its stale detail under another owner.
    pub fn back_to_origin(&mut self) -> bool {
        if self.view != InboxView::Inspector {
            return false;
        }
        self.view = InboxView::Queue;
        let Some(origin) = self.origin.take() else {
            return true;
        };
        self.filter = origin.filter;
        self.show_references = origin.show_references;
        self.frozen_order = origin
            .order
            .into_iter()
            .filter(|id| self.queue.item(id).is_some())
            .collect();
        for id in self.queue.order() {
            if !self.frozen_order.contains(id) {
                self.frozen_order.push(id.clone());
            }
        }
        let visible = self.visible_ids();
        if let Some(selected) = origin
            .selected
            .clone()
            .filter(|selected| visible.iter().any(|id| id == selected))
        {
            if self.selected.as_ref() != Some(&selected) {
                self.selected = Some(selected);
                self.selection_generation = self.selection_generation.wrapping_add(1);
            }
            self.scroll = origin.scroll;
            self.detail_scroll = 0;
            self.notice = None;
            self.ensure_selection_visible();
        } else {
            let previous = origin.selected.as_ref().and_then(|selected| {
                self.queue
                    .order()
                    .iter()
                    .position(|candidate| candidate == selected)
            });
            let next = previous
                .and_then(|previous| {
                    visible.iter().find(|id| {
                        self.queue
                            .order()
                            .iter()
                            .position(|candidate| candidate == *id)
                            .is_some_and(|index| index >= previous)
                    })
                })
                .cloned()
                .or_else(|| visible.last().cloned());
            if self.selected != next {
                self.selected = next;
                self.selection_generation = self.selection_generation.wrapping_add(1);
            }
            self.scroll = origin.scroll;
            self.detail_scroll = 0;
            if origin.selected.is_some() {
                self.notice =
                    Some("The origin run left the queue; kept the nearest row instead.".into());
            }
            self.ensure_selection_visible();
        }
        true
    }

    /// Apply a fresh bounded reduction. Existing displayed order stays frozen
    /// and selection stays pinned to the exact ID; a changed canonical order is
    /// recorded as pending until [`Self::apply_pending_order`].
    pub fn apply_update(&mut self, queue: InboxQueue, availability: InboxAvailability) {
        let old_selected = self.selected.clone();
        let old_visible = self.visible_ids();
        let old_position = old_selected
            .as_ref()
            .and_then(|selected| old_visible.iter().position(|id| id == selected));
        let was_inspector = self.view == InboxView::Inspector;
        self.queue = queue;
        self.availability = availability;
        self.revision_generation = self.revision_generation.wrapping_add(1);

        let canonical = self.queue.order().to_vec();
        let mut next_frozen = Vec::new();
        for id in &self.frozen_order {
            if self.queue.item(id).is_some() {
                next_frozen.push(id.clone());
            }
        }
        for id in &canonical {
            if !next_frozen.contains(id) {
                next_frozen.push(id.clone());
            }
        }
        self.pending_order = (canonical != next_frozen).then_some(canonical);
        self.frozen_order = next_frozen;

        let still_exists = old_selected
            .as_ref()
            .is_some_and(|selected| self.queue.item(selected).is_some());
        if still_exists {
            if was_inspector && self.selected_item().is_none() {
                self.view = InboxView::Queue;
                self.origin = None;
            }
        } else {
            if was_inspector {
                self.view = InboxView::Queue;
                self.origin = None;
            }
            let visible = self.visible_ids();
            let nearest = old_position
                .map(|position| position.min(visible.len().saturating_sub(1)))
                .unwrap_or(0);
            let next = visible.get(nearest).cloned();
            if self.selected != next {
                self.selected = next;
                self.selection_generation = self.selection_generation.wrapping_add(1);
            }
            self.scroll = self.scroll.min(nearest);
            self.detail_scroll = 0;
            if old_selected.is_some() {
                self.notice =
                    Some("The selected run left the queue; kept the nearest row instead.".into());
            }
        }
        self.ensure_selection_visible();
    }

    /// Adopt the latest canonical order while preserving selection by exact ID.
    pub fn apply_pending_order(&mut self) -> bool {
        let Some(order) = self.pending_order.take() else {
            return false;
        };
        self.frozen_order = order
            .into_iter()
            .filter(|id| self.queue.item(id).is_some())
            .collect();
        let selected = self.selected.clone().filter(|selected| {
            self.frozen_order
                .iter()
                .any(|candidate| candidate == selected)
        });
        self.selected = selected;
        self.ensure_selection_visible();
        true
    }

    pub fn activation_request(&self) -> Option<InboxActionRequest> {
        let item = self.selected_item()?;
        Some(InboxActionRequest {
            candidate_id: item.id.clone(),
            scope: item.scope.clone(),
            action: item.action.clone(),
            snapshot_id: item.snapshot_id,
            selection_generation: self.selection_generation,
        })
    }

    /// Capture an async detail request token for the current selection.
    pub fn begin_detail_refresh(&self) -> Option<InboxDetailRequest> {
        let item = self.selected_item()?;
        Some(InboxDetailRequest {
            candidate_id: item.id.clone(),
            scope: item.scope.clone(),
            snapshot_id: item.snapshot_id,
            selection_generation: self.selection_generation,
        })
    }

    /// Accept a detail/route response only for the exact live selection. A
    /// stale response is rejected without changing the current item.
    pub fn accept_detail_response(
        &mut self,
        request: &InboxDetailRequest,
        response: &InboxDetailResponse,
    ) -> Result<(), InboxStaleRejection> {
        if request.selection_generation != self.selection_generation
            || self.selected.as_ref() != Some(&request.candidate_id)
        {
            let rejection = InboxStaleRejection::ChangedGeneration;
            self.notice = Some(rejection.message().to_owned());
            return Err(rejection);
        }
        let Some(item) = self.queue.item(&request.candidate_id) else {
            let rejection = InboxStaleRejection::DifferentOwner;
            self.notice = Some(rejection.message().to_owned());
            return Err(rejection);
        };
        if response.candidate_id != request.candidate_id
            || response.scope != request.scope
            || item.scope != request.scope
        {
            let rejection = InboxStaleRejection::DifferentOwner;
            self.notice = Some(rejection.message().to_owned());
            return Err(rejection);
        }
        if request.snapshot_id != response.snapshot_id || item.snapshot_id != request.snapshot_id {
            let rejection = InboxStaleRejection::ChangedSnapshot;
            self.notice = Some(rejection.message().to_owned());
            return Err(rejection);
        }
        if let Some(route) = &response.native_return {
            self.queue.set_route(&request.candidate_id, route.clone());
        }
        Ok(())
    }

    /// Handle one plain key. Returns the explicit action/exit request without
    /// performing any side effect.
    pub fn handle_key(&mut self, key: KeyCode) -> InboxEvent {
        match self.view {
            InboxView::Queue => match key {
                KeyCode::Esc => InboxEvent::Exit,
                KeyCode::Enter => {
                    if self.open_inspector() {
                        InboxEvent::OpenInspector
                    } else {
                        InboxEvent::None
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_selection(false);
                    InboxEvent::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_selection(true);
                    InboxEvent::None
                }
                KeyCode::Home => {
                    self.select_visible_index(0);
                    InboxEvent::None
                }
                KeyCode::End => {
                    let len = self.visible_ids().len();
                    self.select_visible_index(len.saturating_sub(1));
                    InboxEvent::None
                }
                KeyCode::PageUp => {
                    self.move_selection(false);
                    InboxEvent::None
                }
                KeyCode::PageDown => {
                    self.move_selection(true);
                    InboxEvent::None
                }
                KeyCode::Char('f') => {
                    self.cycle_filter();
                    InboxEvent::None
                }
                KeyCode::Char('0') => {
                    self.set_filter(InboxFilter::All);
                    InboxEvent::None
                }
                KeyCode::Char('1') => {
                    self.set_filter(InboxFilter::NeedsResponse);
                    InboxEvent::None
                }
                KeyCode::Char('2') => {
                    self.set_filter(InboxFilter::ReadyForReview);
                    InboxEvent::None
                }
                KeyCode::Char('3') => {
                    self.set_filter(InboxFilter::Working);
                    InboxEvent::None
                }
                KeyCode::Char('4') => {
                    self.set_filter(InboxFilter::CollectionAttention);
                    InboxEvent::None
                }
                KeyCode::Char('#') => {
                    self.toggle_references();
                    InboxEvent::None
                }
                _ => InboxEvent::None,
            },
            InboxView::Inspector => match key {
                KeyCode::Esc => {
                    if self.back_to_origin() {
                        InboxEvent::Back
                    } else {
                        InboxEvent::None
                    }
                }
                KeyCode::Enter => match self.activation_request() {
                    Some(request) => InboxEvent::Activate(Box::new(request)),
                    None => InboxEvent::None,
                },
                KeyCode::Up | KeyCode::Char('k') => {
                    self.move_selection(false);
                    InboxEvent::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.move_selection(true);
                    InboxEvent::None
                }
                KeyCode::Home => {
                    self.select_visible_index(0);
                    InboxEvent::None
                }
                KeyCode::End => {
                    let len = self.visible_ids().len();
                    self.select_visible_index(len.saturating_sub(1));
                    InboxEvent::None
                }
                KeyCode::PageUp => {
                    let step = usize::from(self.viewport_height.saturating_sub(6).max(1));
                    self.detail_scroll = self.detail_scroll.saturating_sub(step);
                    InboxEvent::None
                }
                KeyCode::PageDown => {
                    let step = usize::from(self.viewport_height.saturating_sub(6).max(1));
                    self.detail_scroll = self.detail_scroll.saturating_add(step);
                    InboxEvent::None
                }
                KeyCode::Char('#') => {
                    self.toggle_references();
                    InboxEvent::None
                }
                _ => InboxEvent::None,
            },
        }
    }
}

impl From<InboxUnauthorizedReason> for InboxAvailability {
    fn from(reason: InboxUnauthorizedReason) -> Self {
        Self::Unauthorized { reason }
    }
}
