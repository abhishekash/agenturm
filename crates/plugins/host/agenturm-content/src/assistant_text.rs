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

/// Completeness and size bounds reported by a provider for one proved reply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssistantReplyBounds {
    /// `text` is only a bounded prefix of the full visible reply.
    pub truncated: bool,
    /// Exact UTF-8 byte length of the full visible reply.
    pub full_bytes: usize,
    /// The provider's returned-text byte limit when truncation was applied.
    pub provider_limit_bytes: Option<usize>,
}

impl AssistantReplyBounds {
    pub fn complete(bytes: usize) -> Self {
        Self {
            truncated: false,
            full_bytes: bytes,
            provider_limit_bytes: None,
        }
    }
}

/// Provider proof plus explicit truncation metadata. The reply fields keep the
/// existing `ProvenAssistantReply` shape for compatibility with existing
/// providers while bounded providers report their exact prefix bounds here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvenAssistantReplyWithBounds {
    pub reply: ProvenAssistantReply,
    pub bounds: AssistantReplyBounds,
}

/// Provider proof with an optional verified ending excerpt. Bounded providers
/// that can prove a suffix set `ending` when `bounds.truncated` is true; older
/// providers stay compatible through the trait default (no ending). `reply.text`
/// remains the verified beginning (or full reply when complete).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvenAssistantReplyExcerpt {
    pub reply: ProvenAssistantReply,
    pub bounds: AssistantReplyBounds,
    pub ending: Option<String>,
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

    /// Prove one selected reply and report whether `text` is only a prefix.
    /// Providers that do not implement explicit bounds stay compatible through
    /// this default, which treats their returned text as complete.
    fn prove_reply_with_bounds(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReplyWithBounds, String> {
        let reply = self.prove_reply(source_path, selection, cancel)?;
        let full_bytes = reply.text.len();
        Ok(ProvenAssistantReplyWithBounds {
            reply,
            bounds: AssistantReplyBounds::complete(full_bytes),
        })
    }

    /// Prove one selected reply with an optional bounded verified ending for
    /// long replies. The default preserves compatibility for existing plugins
    /// by deriving the old prefix-only result.
    fn prove_reply_excerpt(
        &self,
        source_path: &Path,
        selection: &AssistantReplySelection<'_>,
        cancel: Option<&AtomicBool>,
    ) -> Result<ProvenAssistantReplyExcerpt, String> {
        let ProvenAssistantReplyWithBounds { reply, bounds } =
            self.prove_reply_with_bounds(source_path, selection, cancel)?;
        Ok(ProvenAssistantReplyExcerpt {
            reply,
            bounds,
            ending: None,
        })
    }

    /// Recheck the exact source binding at disclosure before any body is used.
    fn verify_source(&self, source_path: &Path, source_binding: &str) -> Result<(), String>;
}
