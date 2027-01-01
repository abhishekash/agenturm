//! Bounded OpenCode SQLite observation and private-reference readers.

#![forbid(unsafe_code)]

mod sqlite;

pub use sqlite::roster::{SESSION_LABELS, SESSION_ROSTER};

pub use sqlite::{
    AssistantTextEvidence, PatchPartEvidence, PromptSourceStamp, ProvenAssistantReplies,
    ProvenAssistantText, ProvenPatchPart, UserPromptEvidence, poll, poll_legacy,
    prove_assistant_replies, prove_patch_part, prove_user_prompts,
};

pub mod capability;
pub mod tracing_setup;
