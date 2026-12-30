//! Bounded Codex source adapter and typed native roster projection.

pub mod roster;
pub use roster::{
    CodexProjectionInput, CodexSessionMetadata, IndexEntry, MAX_FIELD_BYTES, MAX_HEADER_BYTES,
    MAX_INDEX_BYTES, MAX_INDEX_RECORD_BYTES, ObservedCodexRow, RolloutHeader, SessionIndex,
    SessionOwner, StateThreadMetadata, TitleSource, normalize_rollout_path, parse_rollout_header,
    parse_session_index, project_codex_sessions, rollout_source_id,
};

pub mod capability;
pub mod tracing_setup;
