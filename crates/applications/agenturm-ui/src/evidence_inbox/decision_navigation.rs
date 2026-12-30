//! Reusable navigation state for the decision home.
//!
//! This module owns keyboard focus, grouped navigation, the selected stable
//! owner (exact `source`/`session`/`worker` identity, never a title or session
//! alone), the frozen display order while reading, pending changes, the active
//! filter, queue/detail scroll positions, and the return stack used by Back.
//!
//! Selection is anchored to the exact owner identity rather than a volatile
//! candidate revision: if a refresh replaces the selected candidate with a
//! newer candidate for the same owner, selection follows the owner and the
//! selected item always resolves through the newest queue, so stale evidence
//! can never remain on screen. If the owner itself leaves the queue, the
//! nearest visible row is kept and an explicit notice explains what happened.
//!
//! Return frames and exit requests carry exact owner keys so the caller can
//! restore Agents/History navigation without guessing by label or session
//! alone. Text-entry focus suspends all navigation shortcuts.

use std::collections::{BTreeMap, BTreeSet};

use agenturm_kernel::ReadSnapshot;
use agenturm_kernel::exception_candidates::{
    ExceptionCandidateId, ExceptionCategory, ExceptionReduction, ExceptionScope,
};
use crossterm::event::{KeyCode, KeyEvent};

use super::model::{
    InboxCatalog, InboxItem, InboxOwnerKey, InboxQueue, InboxRouteLookup, category_label,
};
use super::render;
use super::state::{
    InboxActionRequest, InboxDetailRequest, InboxDetailResponse, InboxEvent, InboxFilter,
    InboxOrigin, InboxStaleRejection, InboxView,
};
use super::{InboxAvailability, InboxPresentation};

/// Exact owner identity used by decision-home selection and return frames.
///
/// Session and worker identities stay exact; a source-level collection row is
/// kept distinct instead of being joined to a synthetic session. This type is
/// an identity only: ordinary UI must never render its raw fields.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum DecisionOwnerKey {
    Owner(InboxOwnerKey),
    SourceCollection { source_id: String },
}

impl DecisionOwnerKey {
    pub fn from_scope(scope: &ExceptionScope) -> Self {
        match &scope.session_id {
            Some(session_id) => Self::Owner(InboxOwnerKey {
                source_id: scope.source_id.as_str().to_owned(),
                session_id: session_id.clone(),
                worker_id: scope.worker_id.clone(),
            }),
            None => Self::SourceCollection {
                source_id: scope.source_id.as_str().to_owned(),
            },
        }
    }

    pub fn from_item(item: &InboxItem) -> Self {
        Self::from_scope(&item.scope)
    }

    /// Present only for session-scoped rows; source collections stay explicit.
    pub fn inbox_owner(&self) -> Option<&InboxOwnerKey> {
        match self {
            Self::Owner(owner) => Some(owner),
            Self::SourceCollection { .. } => None,
        }
    }

    pub fn source_id(&self) -> &str {
        match self {
            Self::Owner(owner) => &owner.source_id,
            Self::SourceCollection { source_id } => source_id,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Owner(owner) => Some(&owner.session_id),
            Self::SourceCollection { .. } => None,
        }
    }

    pub fn worker_id(&self) -> Option<&str> {
        match self {
            Self::Owner(owner) => owner.worker_id.as_deref(),
            Self::SourceCollection { .. } => None,
        }
    }
}

/// Keyboard focus owned by the decision home. `TextInput` suspends every
/// navigation shortcut so typed text stays literal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecisionFocus {
    #[default]
    Queue,
    Inspector,
    TextInput,
}

impl DecisionFocus {
    pub fn text_input(self) -> bool {
        matches!(self, Self::TextInput)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queue => "Queue",
            Self::Inspector => "Inspector",
            Self::TextInput => "Text input",
        }
    }
}

/// One grouped navigation section in the visible frozen order. Groups are
/// consecutive runs of the same category, matching what the operator sees.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionGroup {
    pub category: ExceptionCategory,
    pub label: &'static str,
    pub ids: Vec<ExceptionCandidateId>,
}

/// Pending changes accumulated since the displayed order was last adopted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecisionPendingChanges {
    pub inserted: usize,
    pub removed: usize,
    pub updated: usize,
    pub reordered: bool,
}

impl DecisionPendingChanges {
    pub fn is_empty(self) -> bool {
        self.inserted == 0 && self.removed == 0 && self.updated == 0 && !self.reordered
    }
}

/// Where Esc at the decision-home queue returns. Existing shell routes stay
/// owned by the shell; this is only a typed request, never a navigation side
/// effect inside the inbox module.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DecisionExitRoute {
    #[default]
    Home,
    Agents,
    History,
}

/// One exact place that can be restored by Back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionPlace {
    pub view: InboxView,
    pub focus: DecisionFocus,
    pub selected: Option<ExceptionCandidateId>,
    pub selected_owner: Option<DecisionOwnerKey>,
    pub filter: InboxFilter,
    pub scroll: usize,
    pub detail_scroll: usize,
    pub show_references: bool,
    pub order: Vec<ExceptionCandidateId>,
    pub snapshot_id: Option<ReadSnapshot>,
}

/// Typed Esc-at-queue request. `owner` and `place` carry exact provenance for
/// Agents/History restoration without clearing the shell's existing history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionExit {
    pub route: DecisionExitRoute,
    pub owner: Option<DecisionOwnerKey>,
    pub place: DecisionPlace,
}

/// Navigation state over one bounded inbox queue projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionNavigation {
    queue: InboxQueue,
    availability: InboxAvailability,
    view: InboxView,
    text_input: bool,
    filter: InboxFilter,
    selected: Option<ExceptionCandidateId>,
    selected_owner: Option<DecisionOwnerKey>,
    show_references: bool,
    frozen_order: Vec<ExceptionCandidateId>,
    pending_order: Option<Vec<ExceptionCandidateId>>,
    pending_inserted: BTreeSet<ExceptionCandidateId>,
    pending_removed: BTreeSet<ExceptionCandidateId>,
    pending_updated: BTreeSet<ExceptionCandidateId>,
    scroll: usize,
    detail_scroll: usize,
    return_stack: Vec<DecisionPlace>,
    selection_generation: u64,
    revision_generation: u64,
    notice: Option<String>,
    viewport_width: u16,
    viewport_height: u16,
    exit_route: DecisionExitRoute,
    exit_owner: Option<DecisionOwnerKey>,
}

impl DecisionNavigation {
    pub fn new(queue: InboxQueue, availability: InboxAvailability) -> Self {
        let order = queue.order().to_vec();
        let mut navigation = Self {
            queue,
            availability,
            view: InboxView::Queue,
            text_input: false,
            filter: InboxFilter::All,
            selected: None,
            selected_owner: None,
            show_references: false,
            frozen_order: order,
            pending_order: None,
            pending_inserted: BTreeSet::new(),
            pending_removed: BTreeSet::new(),
            pending_updated: BTreeSet::new(),
            scroll: 0,
            detail_scroll: 0,
            return_stack: Vec::new(),
            selection_generation: 0,
            revision_generation: 0,
            notice: None,
            viewport_width: 0,
            viewport_height: 0,
            exit_route: DecisionExitRoute::Home,
            exit_owner: None,
        };
        let first = navigation.visible_ids().into_iter().next();
        navigation.selected_owner = first
            .as_ref()
            .and_then(|id| navigation.queue.item(id))
            .map(DecisionOwnerKey::from_item);
        navigation.selected = first;
        navigation
    }

    pub fn from_reduction(
        reduction: &ExceptionReduction,
        catalog: &InboxCatalog,
        routes: &InboxRouteLookup,
        availability: InboxAvailability,
    ) -> Self {
        Self::new(InboxQueue::build(reduction, catalog, routes), availability)
    }

    /// Seed navigation from an existing inbox projection while retaining its
    /// public place metadata so wiring can migrate without losing selection,
    /// filter, scroll or a captured origin.
    pub fn from_inbox_state(state: &super::state::InboxState) -> Self {
        let mut navigation = Self::new(state.queue().clone(), state.availability().clone());
        navigation.view = state.view();
        navigation.filter = state.filter();
        navigation.show_references = state.show_references();
        navigation.frozen_order = state.frozen_order().to_vec();
        navigation.scroll = state.scroll();
        navigation.detail_scroll = state.detail_scroll();
        navigation.selection_generation = state.selection_generation();
        navigation.revision_generation = state.revision_generation();
        navigation.notice = state.notice().map(str::to_owned);
        navigation.selected = state.selected_id().cloned();
        navigation.selected_owner = navigation
            .selected
            .as_ref()
            .and_then(|id| navigation.queue.item(id))
            .map(DecisionOwnerKey::from_item);
        if let Some(origin) = state.origin() {
            let selected_owner = origin
                .selected
                .as_ref()
                .and_then(|id| navigation.queue.item(id))
                .map(DecisionOwnerKey::from_item);
            navigation.return_stack.push(DecisionPlace {
                view: InboxView::Queue,
                focus: DecisionFocus::Queue,
                selected: origin.selected.clone(),
                selected_owner,
                filter: origin.filter,
                scroll: origin.scroll,
                detail_scroll: 0,
                show_references: origin.show_references,
                order: origin.order.clone(),
                snapshot_id: origin.snapshot_id,
            });
        }
        navigation
    }

    pub fn view(&self) -> InboxView {
        self.view
    }

    pub fn focus(&self) -> DecisionFocus {
        if self.text_input {
            DecisionFocus::TextInput
        } else {
            match self.view {
                InboxView::Queue => DecisionFocus::Queue,
                InboxView::Inspector => DecisionFocus::Inspector,
            }
        }
    }

    /// Enter or leave external text-entry focus. While text input is active,
    /// navigation shortcuts and chooser keys are suppressed.
    pub fn set_text_input(&mut self, active: bool) {
        self.text_input = active;
    }

    pub fn text_input(&self) -> bool {
        self.text_input
    }

    pub fn filter(&self) -> InboxFilter {
        self.filter
    }

    pub fn selected_id(&self) -> Option<&ExceptionCandidateId> {
        self.selected.as_ref()
    }

    pub fn selected_owner(&self) -> Option<&DecisionOwnerKey> {
        self.selected_owner.as_ref()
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

    pub fn pending_changes(&self) -> DecisionPendingChanges {
        DecisionPendingChanges {
            inserted: self.pending_inserted.len(),
            removed: self.pending_removed.len(),
            updated: self.pending_updated.len(),
            reordered: self.pending_order.is_some(),
        }
    }

    pub fn has_pending_changes(&self) -> bool {
        !self.pending_changes().is_empty()
    }

    pub fn show_references(&self) -> bool {
        self.show_references
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// Compatibility view of the most recent return frame.
    pub fn origin(&self) -> Option<InboxOrigin> {
        self.return_stack.last().map(|place| InboxOrigin {
            selected: place.selected.clone(),
            filter: place.filter,
            scroll: place.scroll,
            show_references: place.show_references,
            order: place.order.clone(),
            snapshot_id: place.snapshot_id,
        })
    }

    pub fn origin_place(&self) -> Option<&DecisionPlace> {
        self.return_stack.last()
    }

    pub fn return_stack(&self) -> &[DecisionPlace] {
        &self.return_stack
    }

    /// Capture the current place before leaving for an action or detail route.
    /// The frame keeps the exact selected owner so returning never guesses.
    pub fn remember_place(&mut self) -> DecisionPlace {
        let place = self.current_place();
        self.return_stack.push(place.clone());
        place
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

    pub fn enter_from(&mut self, route: DecisionExitRoute, owner: Option<DecisionOwnerKey>) {
        self.exit_route = route;
        self.exit_owner = owner;
    }

    pub fn set_exit_route(&mut self, route: DecisionExitRoute) {
        self.exit_route = route;
    }

    pub fn exit_route(&self) -> DecisionExitRoute {
        self.exit_route
    }

    pub fn set_exit_owner(&mut self, owner: Option<DecisionOwnerKey>) {
        self.exit_owner = owner;
    }

    pub fn exit_owner(&self) -> Option<&DecisionOwnerKey> {
        self.exit_owner.as_ref()
    }

    /// Typed Esc-at-queue request carrying the exact origin owner and place.
    pub fn exit_request(&self) -> DecisionExit {
        DecisionExit {
            route: self.exit_route,
            owner: self.exit_owner.clone(),
            place: self.current_place(),
        }
    }

    /// Existing render convention: the shell calls this before drawing, so
    /// resize preserves selection and keeps it visible without resetting
    /// filter, scroll or the return stack.
    pub fn set_viewport(&mut self, width: u16, height: u16) {
        self.viewport_width = width;
        self.viewport_height = height;
        self.ensure_selection_visible();
    }

    pub fn resize(&mut self, width: u16, height: u16) {
        self.set_viewport(width, height);
    }

    pub fn visible_ids(&self) -> Vec<ExceptionCandidateId> {
        self.frozen_order
            .iter()
            .filter(|id| {
                self.queue
                    .item(id)
                    .is_some_and(|item| filter_matches(self.filter, item.category))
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

    /// Grouped navigation in visible frozen order. Consecutive rows with the
    /// same category form a group; the label is the existing operator-facing
    /// category vocabulary.
    pub fn groups(&self) -> Vec<DecisionGroup> {
        let mut groups: Vec<DecisionGroup> = Vec::new();
        for id in self.visible_ids() {
            let Some(item) = self.queue.item(&id) else {
                continue;
            };
            match groups.last_mut() {
                Some(group) if group.category == item.category => group.ids.push(id),
                _ => groups.push(DecisionGroup {
                    category: item.category,
                    label: category_label(item.category),
                    ids: vec![id],
                }),
            }
        }
        groups
    }

    pub fn selected_group_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.groups()
            .iter()
            .position(|group| group.ids.iter().any(|id| id == selected))
    }

    pub fn select_group(&mut self, category: ExceptionCategory) -> bool {
        let Some(group) = self
            .groups()
            .into_iter()
            .find(|group| group.category == category)
        else {
            return false;
        };
        let Some(id) = group.ids.first().cloned() else {
            return false;
        };
        self.select_id(&id)
    }

    pub fn move_group(&mut self, forward: bool) -> bool {
        let groups = self.groups();
        if groups.is_empty() {
            self.set_selected(None, None, true);
            return false;
        }
        let current = self.selected_group_index();
        let next = match (current, forward) {
            (Some(index), true) => (index + 1) % groups.len(),
            (Some(index), false) => (index + groups.len() - 1) % groups.len(),
            (None, true) => 0,
            (None, false) => groups.len() - 1,
        };
        let target = groups[next].ids.first().cloned();
        let owner = target
            .as_ref()
            .and_then(|id| self.queue.item(id))
            .map(DecisionOwnerKey::from_item);
        self.set_selected(target, owner, true)
    }

    pub fn select_next_group(&mut self) -> bool {
        self.move_group(true)
    }

    pub fn select_previous_group(&mut self) -> bool {
        self.move_group(false)
    }

    pub(super) fn notice_line(&self) -> Option<String> {
        let presentation = self.presentation();
        let pending = self.has_pending_changes();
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

    pub fn header_status(&self) -> String {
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
        if self.has_pending_changes() {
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

    fn current_place(&self) -> DecisionPlace {
        let navigation_focus = match self.view {
            InboxView::Queue => DecisionFocus::Queue,
            InboxView::Inspector => DecisionFocus::Inspector,
        };
        DecisionPlace {
            view: self.view,
            focus: navigation_focus,
            selected: self.selected.clone(),
            selected_owner: self.selected_owner.clone(),
            filter: self.filter,
            scroll: self.scroll,
            detail_scroll: self.detail_scroll,
            show_references: self.show_references,
            order: self.frozen_order.clone(),
            snapshot_id: self.selected_item().and_then(|item| item.snapshot_id),
        }
    }

    fn set_selected(
        &mut self,
        next: Option<ExceptionCandidateId>,
        owner: Option<DecisionOwnerKey>,
        clear_notice: bool,
    ) -> bool {
        let changed = self.selected != next;
        self.selected = next;
        self.selected_owner = owner;
        if changed {
            self.selection_generation = self.selection_generation.wrapping_add(1);
            self.detail_scroll = 0;
            if clear_notice {
                self.notice = None;
            }
            self.ensure_selection_visible();
        }
        changed
    }

    /// Exact-ID selection among currently visible candidates.
    pub fn select_id(&mut self, id: &ExceptionCandidateId) -> bool {
        let visible = self.visible_ids();
        if !visible.iter().any(|candidate| candidate == id) {
            return false;
        }
        let owner = self.queue.item(id).map(DecisionOwnerKey::from_item);
        self.set_selected(Some(id.clone()), owner, true);
        true
    }

    /// Select the first visible candidate belonging to the exact owner.
    pub fn select_owner(&mut self, owner: &DecisionOwnerKey) -> bool {
        let target = self.visible_ids().into_iter().find(|id| {
            self.queue
                .item(id)
                .is_some_and(|item| DecisionOwnerKey::from_item(item) == *owner)
        });
        let Some(target) = target else {
            return false;
        };
        let owner = self.queue.item(&target).map(DecisionOwnerKey::from_item);
        self.set_selected(Some(target), owner, true);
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
        if let Some(owner) = &self.selected_owner
            && let Some(id) = visible.iter().find(|id| {
                self.queue
                    .item(id)
                    .is_some_and(|item| DecisionOwnerKey::from_item(item) == *owner)
            })
        {
            let id = id.clone();
            let owner = self.queue.item(&id).map(DecisionOwnerKey::from_item);
            self.set_selected(Some(id), owner, true);
            return;
        }
        let next = visible.into_iter().next();
        let owner = next
            .as_ref()
            .and_then(|id| self.queue.item(id))
            .map(DecisionOwnerKey::from_item);
        self.set_selected(next, owner, true);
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
            self.set_selected(None, None, true);
            return;
        }
        let index = index.min(visible.len() - 1);
        let id = visible[index].clone();
        let owner = self.queue.item(&id).map(DecisionOwnerKey::from_item);
        self.set_selected(Some(id), owner, true);
    }

    fn move_selection(&mut self, forward: bool) {
        let visible = self.visible_ids();
        if visible.is_empty() {
            self.set_selected(None, None, true);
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
        let id = visible[next].clone();
        let owner = self.queue.item(&id).map(DecisionOwnerKey::from_item);
        self.set_selected(Some(id), owner, true);
    }

    pub fn open_inspector(&mut self) -> bool {
        if self.view != InboxView::Queue {
            return false;
        }
        if self.selected_item().is_none() {
            return false;
        }
        let place = self.current_place();
        self.return_stack.push(place);
        self.view = InboxView::Inspector;
        self.detail_scroll = 0;
        self.notice = None;
        true
    }

    /// Restore the captured origin selection (by exact owner first, then exact
    /// candidate), filter, scroll, reference toggle and frozen order. If the
    /// origin owner left the queue, keep the nearest row and explain it; no
    /// stale evidence from the departed owner is ever shown.
    pub fn back_to_origin(&mut self) -> bool {
        if self.view != InboxView::Inspector {
            return false;
        }
        let Some(place) = self.return_stack.pop() else {
            self.view = InboxView::Queue;
            return true;
        };
        self.restore_place(place);
        true
    }

    pub fn back(&mut self) -> bool {
        self.back_to_origin()
    }

    fn restore_place(&mut self, place: DecisionPlace) {
        self.filter = place.filter;
        self.show_references = place.show_references;
        self.view = place.view;
        self.frozen_order = place
            .order
            .iter()
            .filter(|id| self.queue.item(id).is_some())
            .cloned()
            .collect();
        for id in self.queue.order() {
            if !self.frozen_order.contains(id) {
                self.frozen_order.push(id.clone());
            }
        }
        let canonical = self.queue.order().to_vec();
        self.pending_order = (canonical != self.frozen_order).then_some(canonical);

        let visible = self.visible_ids();
        let mut resolved: Option<(ExceptionCandidateId, DecisionOwnerKey)> = None;
        if let Some(selected) = place
            .selected
            .clone()
            .filter(|selected| visible.iter().any(|id| id == selected))
            && let Some(item) = self.queue.item(&selected)
        {
            resolved = Some((selected, DecisionOwnerKey::from_item(item)));
        }
        if resolved.is_none()
            && let Some(owner) = &place.selected_owner
            && let Some(id) = visible
                .iter()
                .find(|id| {
                    self.queue
                        .item(id)
                        .is_some_and(|item| DecisionOwnerKey::from_item(item) == *owner)
                })
                .cloned()
            && let Some(item) = self.queue.item(&id)
        {
            resolved = Some((id, DecisionOwnerKey::from_item(item)));
        }

        match resolved {
            Some((id, owner)) => {
                let changed = self.selected.as_ref() != Some(&id);
                self.selected = Some(id);
                self.selected_owner = Some(owner);
                if changed {
                    self.selection_generation = self.selection_generation.wrapping_add(1);
                    self.detail_scroll = 0;
                } else {
                    self.detail_scroll = place.detail_scroll;
                }
                self.scroll = place.scroll;
                self.notice = None;
            }
            None => {
                let had_selection = place.selected.is_some() || place.selected_owner.is_some();
                let previous_position = place
                    .selected
                    .as_ref()
                    .and_then(|selected| place.order.iter().position(|id| id == selected));
                let next = nearest_visible_after_missing(
                    &self.queue,
                    &visible,
                    &self.frozen_order,
                    previous_position,
                );
                let next_owner = next
                    .as_ref()
                    .and_then(|id| self.queue.item(id))
                    .map(DecisionOwnerKey::from_item);
                if self.selected != next {
                    self.selection_generation = self.selection_generation.wrapping_add(1);
                }
                self.selected = next;
                self.selected_owner = next_owner;
                self.scroll = place.scroll;
                if place.view == InboxView::Inspector {
                    self.view = InboxView::Queue;
                    self.return_stack.clear();
                }
                self.detail_scroll = 0;
                self.notice = if had_selection {
                    Some(if self.selected.is_some() {
                        "The origin run left the queue; kept the nearest row instead.".into()
                    } else {
                        "The origin run left the queue; no runs remain.".into()
                    })
                } else {
                    None
                };
            }
        }
        self.ensure_selection_visible();
    }

    /// Apply a fresh bounded queue projection. Existing displayed order stays
    /// frozen; a candidate that vanished for the same exact owner is replaced
    /// in place by that owner's new candidate so place and selection survive
    /// without retaining stale evidence. A changed canonical order or newly
    /// inserted rows are recorded as pending until [`Self::apply_pending_order`].
    pub fn apply_update(&mut self, queue: InboxQueue, availability: InboxAvailability) {
        let old_queue = std::mem::replace(&mut self.queue, queue);
        self.availability = availability;
        self.revision_generation = self.revision_generation.wrapping_add(1);

        let old_selected = self.selected.clone();
        let old_owner = self.selected_owner.clone().or_else(|| {
            old_selected
                .as_ref()
                .and_then(|id| old_queue.item(id))
                .map(DecisionOwnerKey::from_item)
        });
        let old_visible = visible_ids_for(&old_queue, &self.frozen_order, self.filter);
        let old_position = old_selected
            .as_ref()
            .and_then(|selected| old_visible.iter().position(|id| id == selected));
        let old_frozen_position = old_selected
            .as_ref()
            .and_then(|selected| self.frozen_order.iter().position(|id| id == selected));
        let was_inspector = self.view == InboxView::Inspector;

        let old_ids: BTreeSet<_> = old_queue.order().iter().cloned().collect();
        let new_ids: BTreeSet<_> = self.queue.order().iter().cloned().collect();
        for id in new_ids.difference(&old_ids) {
            self.pending_inserted.insert(id.clone());
            self.pending_removed.remove(id);
        }
        for id in old_ids.difference(&new_ids) {
            self.pending_removed.insert(id.clone());
            self.pending_inserted.remove(id);
        }
        for id in new_ids.intersection(&old_ids) {
            if let (Some(old), Some(new)) = (old_queue.item(id), self.queue.item(id))
                && old != new
            {
                self.pending_updated.insert(id.clone());
            }
        }

        let mut next_frozen: Vec<ExceptionCandidateId> = Vec::new();
        let mut replacements: BTreeMap<ExceptionCandidateId, ExceptionCandidateId> =
            BTreeMap::new();
        for old_id in &self.frozen_order {
            if self.queue.item(old_id).is_some() {
                if !next_frozen.contains(old_id) {
                    next_frozen.push(old_id.clone());
                }
                continue;
            }
            let Some(old_item) = old_queue.item(old_id) else {
                continue;
            };
            let owner = DecisionOwnerKey::from_item(old_item);
            if let Some(replacement) =
                find_owner_replacement(&self.queue, &owner, old_item, &next_frozen, &replacements)
            {
                replacements.insert(old_id.clone(), replacement.clone());
                next_frozen.push(replacement);
            }
        }
        for id in self.queue.order() {
            if !next_frozen.contains(id) {
                next_frozen.push(id.clone());
            }
        }

        let canonical = self.queue.order().to_vec();
        self.pending_order = (canonical != next_frozen).then_some(canonical);
        self.frozen_order = next_frozen;

        let visible = self.visible_ids();
        if old_selected.is_some() || old_owner.is_some() {
            let mut resolved: Option<(ExceptionCandidateId, DecisionOwnerKey)> = None;
            if let Some(selected) = &old_selected {
                if visible.iter().any(|id| id == selected) {
                    if let Some(item) = self.queue.item(selected) {
                        resolved = Some((selected.clone(), DecisionOwnerKey::from_item(item)));
                    }
                } else if let Some(replacement) = replacements
                    .get(selected)
                    .filter(|replacement| visible.iter().any(|id| id == *replacement))
                    && let Some(item) = self.queue.item(replacement)
                {
                    resolved = Some((replacement.clone(), DecisionOwnerKey::from_item(item)));
                }
            }
            if resolved.is_none()
                && let Some(owner) = &old_owner
                && let Some(id) = visible
                    .iter()
                    .find(|id| {
                        self.queue
                            .item(id)
                            .is_some_and(|item| DecisionOwnerKey::from_item(item) == *owner)
                    })
                    .cloned()
                && let Some(item) = self.queue.item(&id)
            {
                resolved = Some((id, DecisionOwnerKey::from_item(item)));
            }

            match resolved {
                Some((id, owner)) => {
                    let changed = self.selected.as_ref() != Some(&id);
                    self.selected = Some(id);
                    self.selected_owner = Some(owner);
                    if changed {
                        self.selection_generation = self.selection_generation.wrapping_add(1);
                        self.detail_scroll = 0;
                        self.notice = None;
                    }
                }
                None => {
                    let owner_still_exists = old_owner.as_ref().is_some_and(|owner| {
                        self.queue.order().iter().any(|id| {
                            self.queue
                                .item(id)
                                .is_some_and(|item| DecisionOwnerKey::from_item(item) == *owner)
                        })
                    });
                    if was_inspector {
                        self.view = InboxView::Queue;
                        self.return_stack.clear();
                    }
                    let fallback_position = old_position.or(old_frozen_position).unwrap_or(0);
                    let next = visible
                        .get(fallback_position.min(visible.len().saturating_sub(1)))
                        .cloned()
                        .or_else(|| visible.last().cloned());
                    let next_owner = next
                        .as_ref()
                        .and_then(|id| self.queue.item(id))
                        .map(DecisionOwnerKey::from_item);
                    if self.selected != next {
                        self.selection_generation = self.selection_generation.wrapping_add(1);
                    }
                    self.selected = next;
                    self.selected_owner = next_owner;
                    if old_selected.is_some() {
                        self.detail_scroll = 0;
                        self.notice = Some(if self.selected.is_some() {
                            if owner_still_exists {
                                "The selected run is not shown under this filter; kept the nearest row instead."
                                    .into()
                            } else {
                                "The selected run left the queue; kept the nearest row instead."
                                    .into()
                            }
                        } else if owner_still_exists {
                            "The selected run is not shown under this filter; no runs are visible."
                                .into()
                        } else {
                            "The selected run left the queue; no runs remain.".into()
                        });
                    }
                }
            }
        } else {
            let next = visible.first().cloned();
            let next_owner = next
                .as_ref()
                .and_then(|id| self.queue.item(id))
                .map(DecisionOwnerKey::from_item);
            if self.selected != next {
                self.selection_generation = self.selection_generation.wrapping_add(1);
            }
            self.selected = next;
            self.selected_owner = next_owner;
        }
        self.ensure_selection_visible();
    }

    /// Convenience adapter for a freshly projected [`InboxState`]: only its
    /// queue and availability are applied, while this navigation keeps place.
    pub fn apply_inbox_state(&mut self, state: &super::state::InboxState) {
        self.apply_update(state.queue().clone(), state.availability().clone());
    }

    /// Adopt the latest canonical order while preserving selection by exact
    /// owner. Clears pending change markers.
    pub fn apply_pending_order(&mut self) -> bool {
        let pending = self.pending_order.take();
        let adopted = pending.is_some();
        if let Some(order) = pending {
            let mut next: Vec<_> = order
                .into_iter()
                .filter(|id| self.queue.item(id).is_some())
                .collect();
            for id in self.queue.order() {
                if !next.contains(id) {
                    next.push(id.clone());
                }
            }
            self.frozen_order = next;
        }
        self.pending_inserted.clear();
        self.pending_removed.clear();
        self.pending_updated.clear();
        self.ensure_selection_visible();
        adopted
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

    /// Handle one plain navigation key. Text-input focus suppresses every
    /// shortcut. Returns the explicit request without performing side effects.
    pub fn handle_key(&mut self, key: KeyCode) -> InboxEvent {
        if self.text_input {
            return InboxEvent::None;
        }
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
                KeyCode::Tab => {
                    self.move_group(true);
                    InboxEvent::None
                }
                KeyCode::BackTab => {
                    self.move_group(false);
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
                KeyCode::Tab => {
                    self.move_group(true);
                    InboxEvent::None
                }
                KeyCode::BackTab => {
                    self.move_group(false);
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

    /// Route a raw terminal key with explicit text-entry state. Non-plain
    /// chords and any key while a text input is active are ignored completely.
    pub fn handle_key_event(&mut self, key: KeyEvent, text_input_active: bool) -> InboxEvent {
        if text_input_active || self.text_input {
            return InboxEvent::None;
        }
        let Some(code) = crate::keymap::plain(key) else {
            return InboxEvent::None;
        };
        self.handle_key(code)
    }
}

fn filter_matches(filter: InboxFilter, category: ExceptionCategory) -> bool {
    match filter.category() {
        Some(expected) => expected == category,
        // Capture checks are a separate filter, never primary run rows.
        None => !matches!(category, ExceptionCategory::CollectionAttention),
    }
}

fn visible_ids_for(
    queue: &InboxQueue,
    order: &[ExceptionCandidateId],
    filter: InboxFilter,
) -> Vec<ExceptionCandidateId> {
    order
        .iter()
        .filter(|id| {
            queue
                .item(id)
                .is_some_and(|item| filter_matches(filter, item.category))
        })
        .cloned()
        .collect()
}

fn find_owner_replacement(
    queue: &InboxQueue,
    owner: &DecisionOwnerKey,
    old_item: &InboxItem,
    already: &[ExceptionCandidateId],
    replacements: &BTreeMap<ExceptionCandidateId, ExceptionCandidateId>,
) -> Option<ExceptionCandidateId> {
    let mut best: Option<(u8, ExceptionCandidateId)> = None;
    for id in queue.order() {
        if already.contains(id) || replacements.values().any(|used| used == id) {
            continue;
        }
        let Some(item) = queue.item(id) else {
            continue;
        };
        if DecisionOwnerKey::from_item(item) != *owner {
            continue;
        }
        let score = if item.category == old_item.category && item.kind == old_item.kind {
            3
        } else if item.category == old_item.category {
            2
        } else if item.kind == old_item.kind {
            1
        } else {
            0
        };
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, id.clone()));
        }
    }
    best.map(|(_, id)| id)
}

fn nearest_visible_after_missing(
    queue: &InboxQueue,
    visible: &[ExceptionCandidateId],
    frozen_order: &[ExceptionCandidateId],
    previous_position: Option<usize>,
) -> Option<ExceptionCandidateId> {
    if visible.is_empty() {
        return None;
    }
    let Some(previous) = previous_position else {
        return visible.last().cloned();
    };
    visible
        .iter()
        .find(|id| {
            frozen_order
                .iter()
                .position(|candidate| candidate == *id)
                .is_some_and(|index| index >= previous)
        })
        .cloned()
        .or_else(|| visible.last().cloned())
        .or_else(|| {
            queue
                .order()
                .iter()
                .find(|id| visible.contains(id))
                .cloned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;
    use agenturm_kernel::evidence_contracts::{
        CaptureCoverage, CaptureReason, CaptureScope, CaptureState,
    };
    use agenturm_kernel::exception_candidates::reduce_exception_candidates;
    use agenturm_kernel::native_review::NativeRequestKind;
    use agenturm_kernel::work_summary::{
        CheckFact, CheckResult, CoverageState, EvidenceCoverage, FactRef, OutcomeState,
        PendingRequestReason, PendingRequestSummary, SourceSessionKey, SourceSessionSummary,
        SummaryValue, TurnWorkerKey, VerificationStatus, VerificationSummary, WorkSummary,
        WorkSummaryScope,
    };
    use crossterm::event::KeyModifiers;

    const BASE_NS: u64 = 1_798_621_200_000_000_000;
    const SECOND_NS: u64 = 1_000_000_000;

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
        summary.outcome = SummaryValue::Known(agenturm_kernel::work_summary::OutcomeSummary {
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

    fn partial_capture(scope: &ExceptionScope) -> CaptureCoverage {
        CaptureCoverage {
            scope: CaptureScope {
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

    fn catalog_for(tasks: &[(&str, &str)]) -> InboxCatalog {
        let mut catalog = InboxCatalog::default();
        catalog.insert_source("harness.fixture", "Pi");
        for &(session, task) in tasks {
            catalog.insert_owner(
                "harness.fixture",
                session,
                None,
                super::super::model::InboxOwner::new(task, Some("payments-web"), "Pi", None),
            );
        }
        catalog
    }

    fn failed_queue(catalog: &InboxCatalog, entries: &[(&str, u64)]) -> InboxQueue {
        let summaries = entries
            .iter()
            .map(|(session, observed)| {
                let turn = format!("turn-{session}");
                let scope = scope(session, None, Some(&turn));
                failed_check_summary(&scope, &format!("check-{session}"), at(*observed))
            })
            .collect::<Vec<_>>();
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        InboxQueue::build(&reduction, catalog, &InboxRouteLookup::default())
    }

    fn tasks_in_order(nav: &DecisionNavigation) -> Vec<String> {
        nav.visible_ids()
            .iter()
            .filter_map(|id| nav.queue().item(id))
            .map(|item| item.task.clone())
            .collect()
    }

    fn item_id_by_task(nav: &DecisionNavigation, task: &str) -> ExceptionCandidateId {
        nav.queue()
            .items()
            .find(|item| item.task == task)
            .map(|item| item.id.clone())
            .unwrap_or_else(|| panic!("missing item {task}"))
    }

    #[test]
    fn exact_owner_keys_do_not_join_worker_session_or_source_rows() {
        let main = scope("session-team", None, Some("turn-main"));
        let worker = scope("session-team", Some("worker-a"), Some("turn-worker"));
        let source = scope("session-team", None, Some("turn-main"));
        let main_owner = DecisionOwnerKey::from_scope(&main);
        let worker_owner = DecisionOwnerKey::from_scope(&worker);
        assert_ne!(main_owner, worker_owner);
        assert_eq!(main_owner.session_id(), Some("session-team"));
        assert_eq!(main_owner.worker_id(), None);
        assert_eq!(worker_owner.worker_id(), Some("worker-a"));

        let mut source_scope = source;
        source_scope.session_id = None;
        let source_owner = DecisionOwnerKey::from_scope(&source_scope);
        assert_ne!(source_owner, main_owner);
        assert_eq!(source_owner.session_id(), None);
        assert!(source_owner.inbox_owner().is_none());
    }

    #[test]
    fn selection_survives_insertion_and_reorder_with_frozen_order_and_pending_changes() {
        let catalog = catalog_for(&[
            ("session-a", "Task A"),
            ("session-b", "Task B"),
            ("session-c", "Task C"),
        ]);
        // Newer failures order first: A then B.
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        nav.set_viewport(80, 24);
        let b_id = item_id_by_task(&nav, "Task B");
        assert_eq!(tasks_in_order(&nav), vec!["Task A", "Task B"]);
        assert!(nav.select_id(&b_id));
        let b_owner = nav.selected_owner().cloned().expect("owner selected");

        // Insert C at the canonical front. Displayed order stays frozen and
        // selection remains pinned to B's exact owner and candidate.
        nav.apply_update(
            failed_queue(
                &catalog,
                &[("session-a", 200), ("session-b", 100), ("session-c", 300)],
            ),
            InboxAvailability::Ready,
        );
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert_eq!(nav.selected_owner(), Some(&b_owner));
        assert_eq!(
            nav.frozen_order()
                .iter()
                .map(|id| nav.queue().item(id).unwrap().task.as_str())
                .collect::<Vec<_>>(),
            vec!["Task A", "Task B", "Task C"]
        );
        assert!(nav.pending_reorder());
        let pending = nav.pending_changes();
        assert_eq!(pending.inserted, 1);
        assert_eq!(pending.removed, 0);
        assert!(pending.reordered);
        assert!(nav.notice_line().unwrap().contains("New items"));
        assert!(nav.apply_pending_order());
        assert_eq!(
            nav.frozen_order()
                .iter()
                .map(|id| nav.queue().item(id).unwrap().task.as_str())
                .collect::<Vec<_>>(),
            vec!["Task C", "Task A", "Task B"]
        );
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert!(nav.pending_changes().is_empty());

        // Reordering the canonical list keeps the frozen order and exact
        // selected owner until the pending order is explicitly applied.
        nav.apply_update(
            failed_queue(&catalog, &[("session-a", 50), ("session-b", 400)]),
            InboxAvailability::Ready,
        );
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert_eq!(nav.selected_owner(), Some(&b_owner));
        assert!(nav.pending_reorder());
        let frozen_before = nav.frozen_order().to_vec();
        assert_eq!(
            frozen_before
                .iter()
                .filter_map(|id| nav.queue().item(id))
                .map(|item| item.task.as_str())
                .collect::<Vec<_>>(),
            vec!["Task A", "Task B"]
        );
        assert!(nav.apply_pending_order());
        assert_eq!(
            nav.frozen_order()
                .iter()
                .map(|id| nav.queue().item(id).unwrap().task.as_str())
                .collect::<Vec<_>>(),
            vec!["Task B", "Task A"]
        );
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert_eq!(nav.selected_owner(), Some(&b_owner));
        assert!(!nav.pending_reorder());
        assert!(nav.pending_changes().is_empty());
    }

    #[test]
    fn owner_selection_survives_candidate_replacement_without_stale_evidence() {
        let catalog = catalog_for(&[("session-a", "Task A"), ("session-b", "Task B")]);
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        nav.set_viewport(80, 24);
        let old_a = item_id_by_task(&nav, "Task A");
        assert!(nav.select_id(&old_a));
        let owner = nav.selected_owner().cloned().expect("owner selected");
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        let old_request = nav.begin_detail_refresh().expect("detail token");

        // Same exact owner, newer recorded fact/event: the candidate ID changes.
        let new_scope = scope("session-a", None, Some("turn-session-a"));
        let summaries = vec![
            failed_check_summary(&new_scope, "check-session-a-new", at(300)),
            {
                let scope = scope("session-b", None, Some("turn-session-b"));
                failed_check_summary(&scope, "check-session-b", at(100))
            },
        ];
        let reduction = reduce_exception_candidates(&summaries, &[], false);
        nav.apply_update(
            InboxQueue::build(&reduction, &catalog, &InboxRouteLookup::default()),
            InboxAvailability::Ready,
        );

        let new_a = item_id_by_task(&nav, "Task A");
        assert_ne!(new_a, old_a);
        assert_eq!(nav.view(), InboxView::Inspector);
        assert_eq!(nav.selected_owner(), Some(&owner));
        assert_eq!(nav.selected_id(), Some(&new_a));
        assert_eq!(nav.selected_item().unwrap().id, new_a);
        assert_eq!(
            nav.frozen_order().first(),
            Some(&new_a),
            "replacement keeps the selected owner's place in the frozen order"
        );
        // A late response for the replaced candidate is rejected, never shown.
        let stale = nav.accept_detail_response(
            &old_request,
            &InboxDetailResponse {
                candidate_id: old_a.clone(),
                scope: old_request.scope.clone(),
                snapshot_id: old_request.snapshot_id,
                native_return: None,
            },
        );
        assert_eq!(stale, Err(InboxStaleRejection::ChangedGeneration));
        assert!(nav.notice().unwrap().contains("Late response"));

        // Esc restores the queue place on the exact owner's current candidate.
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Queue);
        assert_eq!(nav.selected_owner(), Some(&owner));
        assert_eq!(nav.selected_id(), Some(&new_a));
        assert!(nav.selected_item().is_some_and(|item| item.id == new_a));
        assert!(!nav.notice().unwrap_or_default().contains("left the queue"));
    }

    #[test]
    fn resize_preserves_selection_filter_and_scroll_visibility() {
        let tasks = (0..12)
            .map(|index| (format!("session-{index}"), format!("Task {index}")))
            .collect::<Vec<_>>();
        let task_refs = tasks
            .iter()
            .map(|(session, task)| (session.as_str(), task.as_str()))
            .collect::<Vec<_>>();
        let catalog = catalog_for(&task_refs);
        let entries = (0..12)
            .map(|index| {
                let session = format!("session-{index}");
                (session, 1200 - index * 100)
            })
            .collect::<Vec<_>>();
        let entry_refs = entries
            .iter()
            .map(|(session, observed)| (session.as_str(), *observed))
            .collect::<Vec<_>>();
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &entry_refs),
            InboxAvailability::Ready,
        );
        nav.set_filter(InboxFilter::ReadyForReview);
        nav.set_viewport(80, 20);
        let target = item_id_by_task(&nav, "Task 8");
        assert!(nav.select_id(&target));
        let owner = nav.selected_owner().cloned().expect("owner selected");
        nav.set_viewport(80, 20);
        let scroll_before = nav.scroll();
        assert!(scroll_before > 0, "selection scrolls into view");
        assert!(nav.selected_id().is_some_and(|id| {
            let position = nav.visible_ids().iter().position(|id2| id2 == id);
            let capacity = render::queue_capacity_items(80, 20, nav.notice_line().is_some());
            position.is_some_and(|position| {
                position >= nav.scroll() && position < nav.scroll() + capacity
            })
        }));

        // Shrink to the minimum-size convention and then grow again.
        nav.set_viewport(60, 18);
        assert_eq!(nav.filter(), InboxFilter::ReadyForReview);
        assert_eq!(nav.selected_id(), Some(&target));
        assert_eq!(nav.selected_owner(), Some(&owner));
        nav.set_viewport(80, 20);
        assert_eq!(nav.selected_id(), Some(&target));
        assert_eq!(nav.selected_owner(), Some(&owner));
        assert_eq!(nav.filter(), InboxFilter::ReadyForReview);
        let capacity = render::queue_capacity_items(80, 20, nav.notice_line().is_some());
        let position = nav
            .visible_ids()
            .iter()
            .position(|id| id == &target)
            .unwrap();
        assert!(
            position >= nav.scroll() && position < nav.scroll() + capacity,
            "selected row stays visible after resize"
        );
        assert!(nav.scroll() <= nav.visible_ids().len().saturating_sub(capacity));
    }

    #[test]
    fn esc_restores_origin_selection_filter_order_and_scroll_after_refresh() {
        let catalog = catalog_for(&[
            ("session-a", "Task A"),
            ("session-b", "Task B"),
            ("session-c", "Task C"),
            ("session-d", "Task D"),
        ]);
        let mut nav = DecisionNavigation::new(
            failed_queue(
                &catalog,
                &[("session-a", 200), ("session-b", 100), ("session-c", 50)],
            ),
            InboxAvailability::Ready,
        );
        nav.set_filter(InboxFilter::ReadyForReview);
        nav.toggle_references();
        nav.set_viewport(80, 8);
        let b_id = item_id_by_task(&nav, "Task B");
        let b_owner = nav
            .queue()
            .item(&b_id)
            .map(DecisionOwnerKey::from_item)
            .unwrap();
        assert!(nav.select_id(&b_id));
        let scroll_origin = nav.scroll();
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);

        // While reading, move to another row and receive an inserted row.
        assert_eq!(nav.handle_key(KeyCode::Down), InboxEvent::None);
        assert_ne!(nav.selected_id(), Some(&b_id));
        nav.apply_update(
            failed_queue(
                &catalog,
                &[
                    ("session-a", 200),
                    ("session-b", 100),
                    ("session-c", 50),
                    ("session-d", 300),
                ],
            ),
            InboxAvailability::Ready,
        );
        assert!(nav.pending_reorder());
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Queue);
        assert_eq!(nav.filter(), InboxFilter::ReadyForReview);
        assert!(nav.show_references());
        assert_eq!(nav.selected_owner(), Some(&b_owner));
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert_eq!(nav.return_stack().len(), 0);
        assert!(nav.origin_place().is_none());
        assert_eq!(nav.scroll(), scroll_origin);
        assert_eq!(
            nav.frozen_order()
                .iter()
                .map(|id| nav.queue().item(id).unwrap().task.as_str())
                .collect::<Vec<_>>(),
            vec!["Task A", "Task B", "Task C", "Task D"]
        );
    }

    #[test]
    fn disappearing_selected_item_is_explained_and_drops_stale_detail() {
        let catalog = catalog_for(&[
            ("session-a", "Task A"),
            ("session-b", "Task B"),
            ("session-c", "Task C"),
        ]);
        let mut nav = DecisionNavigation::new(
            failed_queue(
                &catalog,
                &[("session-a", 200), ("session-b", 100), ("session-c", 50)],
            ),
            InboxAvailability::Ready,
        );
        nav.set_viewport(80, 24);
        let b_id = item_id_by_task(&nav, "Task B");
        assert!(nav.select_id(&b_id));
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);

        nav.apply_update(
            failed_queue(&catalog, &[("session-a", 200), ("session-c", 50)]),
            InboxAvailability::Ready,
        );
        assert_eq!(nav.view(), InboxView::Queue);
        assert_ne!(nav.selected_id(), Some(&b_id));
        assert!(
            nav.selected_item()
                .is_some_and(|item| item.task == "Task A" || item.task == "Task C"),
            "nearest surviving row selected"
        );
        assert!(
            nav.notice().unwrap().contains("left the queue"),
            "{:?}",
            nav.notice()
        );
        assert!(nav.return_stack().is_empty());
        assert!(nav.origin_place().is_none());
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Exit);
        let pending = nav.pending_changes();
        assert_eq!(pending.removed, 1);
        assert!(nav.selected_item().is_some());
    }

    #[test]
    fn disappearing_origin_item_is_explained_on_back() {
        let catalog = catalog_for(&[
            ("session-a", "Task A"),
            ("session-b", "Task B"),
            ("session-c", "Task C"),
        ]);
        let mut nav = DecisionNavigation::new(
            failed_queue(
                &catalog,
                &[("session-a", 200), ("session-b", 100), ("session-c", 50)],
            ),
            InboxAvailability::Ready,
        );
        nav.set_viewport(80, 24);
        let b_id = item_id_by_task(&nav, "Task B");
        assert!(nav.select_id(&b_id));
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        // Move to A, then B leaves the queue while A remains selected.
        assert_eq!(nav.handle_key(KeyCode::Up), InboxEvent::None);
        assert_eq!(nav.view(), InboxView::Inspector);
        nav.apply_update(
            failed_queue(&catalog, &[("session-a", 200), ("session-c", 50)]),
            InboxAvailability::Ready,
        );
        assert_eq!(nav.view(), InboxView::Inspector);
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Queue);
        assert_ne!(nav.selected_id(), Some(&b_id));
        assert!(
            nav.selected_item()
                .is_some_and(|item| item.task == "Task C")
        );
        assert!(
            nav.notice().unwrap().contains("origin run left the queue"),
            "{:?}",
            nav.notice()
        );
    }

    #[test]
    fn text_input_focus_suppresses_shortcuts_and_restores_focus() {
        let catalog = catalog_for(&[("session-a", "Task A"), ("session-b", "Task B")]);
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        let before_selected = nav.selected_id().cloned();
        nav.set_text_input(true);
        assert_eq!(nav.focus(), DecisionFocus::TextInput);
        for key in [
            KeyCode::Esc,
            KeyCode::Enter,
            KeyCode::Char('f'),
            KeyCode::Char('j'),
            KeyCode::Char('1'),
            KeyCode::Tab,
        ] {
            assert_eq!(nav.handle_key(key), InboxEvent::None);
            assert_eq!(
                nav.handle_key_event(KeyEvent::new(key, KeyModifiers::NONE), false),
                InboxEvent::None
            );
        }
        assert_eq!(nav.selected_id(), before_selected.as_ref());
        assert_eq!(nav.filter(), InboxFilter::All);
        assert_eq!(nav.view(), InboxView::Queue);

        nav.set_text_input(false);
        assert_eq!(nav.focus(), DecisionFocus::Queue);
        // A non-plain chord is also never a navigation shortcut.
        assert_eq!(
            nav.handle_key_event(
                KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
                false
            ),
            InboxEvent::None
        );
        assert_eq!(nav.filter(), InboxFilter::All);
        // Explicit text-input argument suppresses even when focus was Queue.
        assert_eq!(
            nav.handle_key_event(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE), true),
            InboxEvent::None
        );
        assert_eq!(nav.filter(), InboxFilter::All);

        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        nav.set_text_input(true);
        assert_eq!(nav.focus(), DecisionFocus::TextInput);
        assert_eq!(
            nav.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false),
            InboxEvent::None
        );
        assert_eq!(nav.view(), InboxView::Inspector);
        nav.set_text_input(false);
        assert_eq!(nav.focus(), DecisionFocus::Inspector);
        assert_eq!(
            nav.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), false),
            InboxEvent::Back
        );
        assert_eq!(nav.view(), InboxView::Queue);
    }

    #[test]
    fn agents_and_history_navigation_origin_is_preserved() {
        let catalog = catalog_for(&[("session-a", "Task A"), ("session-b", "Task B")]);
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        let b_id = item_id_by_task(&nav, "Task B");
        assert!(nav.select_id(&b_id));
        let owner = nav.selected_owner().cloned().expect("owner selected");
        nav.enter_from(DecisionExitRoute::History, Some(owner.clone()));
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        // Shell navigation keys that the inbox does not own stay unhandled so
        // existing Agents/History destination routing remains available.
        assert_eq!(nav.handle_key(KeyCode::Char('5')), InboxEvent::None);
        assert_eq!(nav.handle_key(KeyCode::Char('q')), InboxEvent::None);
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Exit);
        let exit = nav.exit_request();
        assert_eq!(exit.route, DecisionExitRoute::History);
        assert_eq!(exit.owner.as_ref(), Some(&owner));
        assert_eq!(exit.place.view, InboxView::Queue);
        assert_eq!(exit.place.selected.as_ref(), Some(&b_id));
        assert_eq!(exit.place.selected_owner.as_ref(), Some(&owner));

        let mut agents = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        agents.enter_from(DecisionExitRoute::Agents, None);
        assert_eq!(agents.handle_key(KeyCode::Esc), InboxEvent::Exit);
        assert_eq!(agents.exit_request().route, DecisionExitRoute::Agents);
        assert_eq!(agents.exit_request().owner, None);
        assert!(agents.exit_request().place.selected_owner.is_some());
    }

    #[test]
    fn grouped_navigation_moves_between_categories_and_preserves_owner() {
        let working_new = scope("session-working-new", None, Some("turn-w1"));
        let request = scope("session-request", None, Some("turn-r"));
        let failure = scope("session-failure", None, Some("turn-f"));
        let collection = scope("session-collection", None, Some("turn-c"));
        let summaries = vec![
            running_summary(&working_new, "run-new", at(200)),
            pending_summary(&request, "request-open", at(50), false),
            failed_check_summary(&failure, "check-failed", at(300)),
        ];
        let reduction =
            reduce_exception_candidates(&summaries, &[partial_capture(&collection)], false);
        let catalog = catalog_for(&[
            ("session-working-new", "Working task"),
            ("session-request", "Approval task"),
            ("session-failure", "Checkout review"),
            ("session-collection", "Collection task"),
        ]);
        let mut nav = DecisionNavigation::new(
            InboxQueue::build(&reduction, &catalog, &InboxRouteLookup::default()),
            InboxAvailability::Ready,
        );
        assert_eq!(
            nav.groups()
                .iter()
                .map(|group| group.label)
                .collect::<Vec<_>>(),
            vec!["Needs you", "Review", "Working"]
        );
        assert!(nav.selected_owner().is_some());
        assert!(nav.select_next_group());
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::ReadyForReview)
        );
        assert!(nav.select_next_group());
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::Working)
        );
        assert!(nav.select_next_group());
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::NeedsResponse)
        );
        assert!(nav.select_previous_group());
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::Working)
        );
        assert_eq!(nav.handle_key(KeyCode::Tab), InboxEvent::None);
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::NeedsResponse)
        );
        assert_eq!(nav.handle_key(KeyCode::BackTab), InboxEvent::None);
        assert_eq!(
            nav.selected_item().map(|item| item.category),
            Some(ExceptionCategory::Working)
        );
        assert!(nav.select_group(ExceptionCategory::ReadyForReview));
        assert_eq!(
            nav.selected_item().map(|item| item.task.as_str()),
            Some("Checkout review")
        );
        nav.set_filter(InboxFilter::CollectionAttention);
        assert_eq!(
            nav.groups()
                .iter()
                .map(|group| group.label)
                .collect::<Vec<_>>(),
            vec!["Capture"]
        );
        assert_eq!(
            nav.selected_item().map(|item| item.task.as_str()),
            Some("Collection task")
        );
    }

    #[test]
    fn pending_changes_track_updates_and_clear_on_adoption() {
        let request = scope("session-request", None, Some("turn-r"));
        let catalog = catalog_for(&[("session-request", "Approval task")]);
        let initial = reduce_exception_candidates(
            &[pending_summary(&request, "request-open", at(50), false)],
            &[],
            false,
        );
        let mut nav = DecisionNavigation::new(
            InboxQueue::build(&initial, &catalog, &InboxRouteLookup::default()),
            InboxAvailability::Ready,
        );
        let selected_id = nav.selected_id().cloned().expect("selected");
        let updated = reduce_exception_candidates(
            &[pending_summary(&request, "request-open", at(50), true)],
            &[],
            false,
        );
        nav.apply_update(
            InboxQueue::build(&updated, &catalog, &InboxRouteLookup::default()),
            InboxAvailability::Ready,
        );
        assert_eq!(nav.selected_id(), Some(&selected_id));
        let pending = nav.pending_changes();
        assert_eq!(pending.inserted, 0);
        assert_eq!(pending.removed, 0);
        assert_eq!(pending.updated, 1);
        assert!(!pending.reordered);
        assert!(nav.has_pending_changes());
        assert!(nav.header_status().contains("New items"));
        // No order was pending, but adoption still clears pending markers.
        assert!(!nav.apply_pending_order());
        assert!(nav.pending_changes().is_empty());
        assert!(!nav.header_status().contains("New items"));

        nav.apply_update(
            InboxQueue::build(
                &reduce_exception_candidates(&[], &[], false),
                &catalog,
                &InboxRouteLookup::default(),
            ),
            InboxAvailability::Ready,
        );
        assert!(nav.selected_id().is_none());
        assert_eq!(nav.selected_owner(), None);
        assert!(nav.notice().unwrap().contains("no runs remain"));
        assert_eq!(nav.pending_changes().removed, 1);
    }

    #[test]
    fn remember_place_and_back_support_nested_returns_over_exact_owners() {
        let catalog = catalog_for(&[("session-a", "Task A"), ("session-b", "Task B")]);
        let mut nav = DecisionNavigation::new(
            failed_queue(&catalog, &[("session-a", 200), ("session-b", 100)]),
            InboxAvailability::Ready,
        );
        let b_id = item_id_by_task(&nav, "Task B");
        assert!(nav.select_id(&b_id));
        assert_eq!(nav.handle_key(KeyCode::Enter), InboxEvent::OpenInspector);
        let saved = nav.remember_place();
        assert_eq!(saved.view, InboxView::Inspector);
        assert_eq!(saved.selected.as_ref(), Some(&b_id));
        assert_eq!(saved.selected_owner, nav.selected_owner().cloned());
        assert_eq!(nav.return_stack().len(), 2);
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Inspector);
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert_eq!(nav.handle_key(KeyCode::Esc), InboxEvent::Back);
        assert_eq!(nav.view(), InboxView::Queue);
        assert_eq!(nav.selected_id(), Some(&b_id));
        assert!(nav.origin_place().is_none());
    }
}
