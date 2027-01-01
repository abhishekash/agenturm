//! Optional provider capability for separately authorized assistant replies.
//!
//! This contract is negotiated per registered content provider. Shared host,
//! store, CLI and UI code must not branch on provider names. A provider that
//! does not register this capability refuses assistant-reply disclosure while
//! keeping existing user-prompt reads intact.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Exact retained coordinates for one selected visible assistant reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssistantReplySelection<'a> {
    pub session_id: &'a str,
    pub worker_id: Option<&'a str>,
    pub event_id: &'a str,
    pub turn_id: &'a str,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    /// Committed source checkpoint carried by the retained admission.
    pub cursor: &'a str,
    /// Optional per-row admission digest proof.
    pub admitted_cursor: Option<&'a str>,
}

/// Whether explicit completion evidence was observed for the selected reply.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AssistantReplyFinality {
    /// A recorded completion boundary closed this reply turn.
    Complete,
    /// No completion boundary was observed; the reply is the latest visible one.
    Latest,
}

/// One visible reply proved from the provider's own bounded read transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvenAssistantReply {
    pub text: String,
    pub event_id: String,
    pub turn_id: String,
    pub revision: u32,
    pub observed_at_unix_ns: u64,
    pub finality: AssistantReplyFinality,
    /// Opaque provider source binding, rechecked before terminal disclosure.
    pub source_binding: String,
}

/// Registered optional provider capability. Implementations own native format
/// parsing and must exclude reasoning, tool payloads, system/context envelopes
/// and intermediate progress from the returned visible answer.
pub trait AssistantTextProvider: Send + Sync {
    /// Prove one selected reply from a bounded read of the current source.
    fn prove_reply(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReply, String>;

    /// Recheck the exact source binding at disclosure before any body is used.
    fn verify_source(&self, source_path: &Path, source_binding: &str) -> Result<(), String>;
}
