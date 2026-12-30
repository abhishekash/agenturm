//! Native display metadata for the registered Pi harness.
//!
//! The standard `SESSION_LABELS` reader preserves the original Pi roster
//! contract, including folding the explicit opt-in first-request title into
//! `title` when no explicit name remains. New host code that needs verified
//! explicit names separately from opt-in prompt-derived text consumes the
//! additive `PiSessionProjection` through `project_session`.
#![forbid(unsafe_code)]

mod roster;
pub use roster::{
    PiSessionProjection, ROSTER_FORMAT, SESSION_LABELS, SESSION_ROSTER, project_session,
};

pub mod capability;
pub mod tracing_setup;
