//! Changes surface models: file list, authorized diff and exact links.
//!
//! Foundation models are pure data so the host can feed admitted observations
//! and legacy archive records without adding provider branches to the UI.

#![allow(dead_code)] // Wired into the Changes view by integration work.

pub mod diff;
pub mod links;
pub mod list;
