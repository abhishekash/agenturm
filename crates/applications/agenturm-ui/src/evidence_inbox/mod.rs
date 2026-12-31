//! Opt-in evidence review inbox: exception queue, summary inspector and one
//! safe next action per selected run.
//!
//! This module is deliberately self-contained and provider-neutral. It consumes
//! the ER-02 [`agenturm_kernel::exception_candidates::ExceptionReduction`]
//! contract, safe display metadata supplied by the caller, and the ER-05 typed
//! native-return state, and renders ordinary rows without raw identifiers. Raw
//! provenance stays behind the existing technical-references toggle (`#`).
//!
//! The module never creates a risk score, never generates status with a model,
//! never executes a command, never approves a request, never creates a content
//! grant and never claims verification of a current worktree or an independent
//! check. A recorded pass describes retained evidence only; acknowledgement is
//! not a verification state.
//!
//! Integration: the shared shell owns the Home/opt-in route and keymap. Build
//! an [`InboxCatalog`] from already-safe display labels (never raw source,
//! session, path or payload text), map ER-05 route states into
//! [`InboxRouteLookup`], and construct [`InboxState::from_reduction`] with the
//! explicit [`InboxAvailability`]. The caller forwards plain keys through
//! [`InboxState::handle_key`] (`Esc`, `Enter`, arrows/`j`/`k`, `Home`/`End`,
//! `PgUp`/`PgDn`, `f`, `0`-`4`, `#`), calls [`InboxState::set_viewport`]
//! before [`draw`], reconciles refreshes with [`InboxState::apply_update`] and
//! [`InboxState::apply_pending_order`], and handles detail responses through
//! [`InboxState::begin_detail_refresh`] and
//! [`InboxState::accept_detail_response`]. It performs the explicit action
//! described by [`InboxEvent::Activate`] (including ER-05's immediate handoff
//! recheck before presenting a native return or copy fallback).

pub mod decision_copy;
pub mod decision_home;
mod decision_navigation;
pub mod decision_review;
mod model;
mod render;
pub mod return_action;
mod state;
#[cfg(test)]
mod tests;

pub use decision_navigation::{
    DecisionExit, DecisionExitRoute, DecisionFocus, DecisionGroup, DecisionNavigation,
    DecisionOwnerKey, DecisionPendingChanges, DecisionPlace,
};
pub use model::{
    InboxAction, InboxActionKind, InboxActionTarget, InboxCatalog, InboxCounts, InboxFact,
    InboxItem, InboxNativeReturn, InboxOwner, InboxOwnerKey, InboxQueue, InboxRouteLookup,
    human_time,
};
pub use render::draw;
pub use state::{
    InboxActionRequest, InboxDetailRequest, InboxDetailResponse, InboxEvent, InboxFilter,
    InboxOrigin, InboxStaleRejection, InboxState, InboxView,
};

/// Explicit availability of the inbox projection. Loading and unauthorized
/// states are supplied by the caller, never inferred from missing rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum InboxAvailability {
    #[default]
    Ready,
    Loading,
    Unauthorized {
        reason: InboxUnauthorizedReason,
    },
}

/// Closed reasons the review scope is not available to this surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxUnauthorizedReason {
    PermissionDenied,
    SourceUnavailable,
    Withheld,
}

impl InboxUnauthorizedReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::PermissionDenied => "Permission denied",
            Self::SourceUnavailable => "Source unavailable",
            Self::Withheld => "Evidence withheld",
        }
    }

    /// One safe next action. Never creates or widens a content grant.
    pub fn next_action(self) -> &'static str {
        match self {
            Self::PermissionDenied => "Permission denied · use existing grant controls or Esc back",
            Self::SourceUnavailable => "Source unavailable · refresh or Esc back",
            Self::Withheld => "Evidence withheld · Esc back",
        }
    }
}

/// Derived presentation state for the queue. Everything except the explicit
/// caller availability is computed from the bounded reduction coverage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxPresentation {
    Loading,
    Unauthorized { reason: InboxUnauthorizedReason },
    Empty,
    FilterEmpty,
    Partial,
    Ready,
}

impl InboxPresentation {
    pub fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading",
            Self::Unauthorized { .. } => "Unauthorized",
            Self::Empty => "All clear",
            Self::FilterEmpty => "No runs here",
            Self::Partial => "Partial history",
            Self::Ready => "Ready",
        }
    }

    /// The next action every empty/loading/unauthorized state must explain.
    /// Text is concise enough to stay visible at 60 columns.
    pub fn next_action(self) -> &'static str {
        match self {
            Self::Loading => "Loading saved evidence · Esc back",
            Self::Unauthorized { reason } => reason.next_action(),
            Self::Empty => "No runs need review · Esc back to Agents",
            Self::FilterEmpty => "No runs here · 0 show all",
            Self::Partial => "R reload · Esc back to Agents",
            Self::Ready => "Select a run · Enter open",
        }
    }
}
