//! Native display metadata for the registered Claude Code harness.
//!
//! Native transcript parsing is owned by this crate. The standard roster
//! registration projects only explicit verified metadata into `SessionLabel`;
//! richer harness-owned fields remain separate in `ClaudeSessionProjection`.

#![forbid(unsafe_code)]

mod roster;

pub use roster::{
    ClaudeSessionProjection, ROSTER_FORMAT, SESSION_LABELS, SESSION_ROSTER, project_session,
};

pub mod capability;
pub mod tracing_setup;
