//! Bounded OpenCode SQLite observation and private-reference readers.

#![forbid(unsafe_code)]

mod sqlite;

pub use sqlite::{
    PatchPartEvidence, PromptSourceStamp, ProvenPatchPart, UserPromptEvidence, poll, poll_legacy,
    prove_patch_part, prove_user_prompts,
};

pub const LABEL_READER: agenturm_protocol::roster::SessionLabelReader =
    agenturm_protocol::roster::SessionLabelReader {
        plugin_id: "example.rust-opencode-harness",
        read: |path, cursor, sessions| {
            sqlite::session_labels(path, cursor, sessions).unwrap_or_default()
        },
    };
pub mod tracing_setup;
