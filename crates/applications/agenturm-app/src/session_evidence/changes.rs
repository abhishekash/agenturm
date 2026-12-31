//! Changes and existing diff evidence.
//!
//! This module is the typed evidence inventory and projection layer behind
//! the Changes surface. It consumes only admitted observations and bounded
//! legacy archive records: it never reads the ambient working tree, never
//! infers a write from a read, and never turns an unscoped checkout state into
//! a session-wide file delta.

#![allow(dead_code)] // Wired into the Changes surface by integration work.

pub(crate) mod diff;
pub(crate) mod facts;
pub(crate) mod group;
pub(crate) mod links;
pub(crate) mod projection;
